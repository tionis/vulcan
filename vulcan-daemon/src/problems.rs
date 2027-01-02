//! Sync problems (`docs/specs/git-sync/sync-notices.md`): one per wiki and
//! cause, opened once, reminded rarely, and fixed once, across daemon
//! restarts.
//!
//! The tracker turns finished jobs into problems and problems into notices.
//! What the daemon fixes by itself stays out of the sinks: a `persisting`
//! problem notifies only once it has lasted `transient_minutes` over at
//! least two failing cycles, a `needs-you` problem notifies when the cycle
//! that shows it ends, and a problem that resolves before anyone heard of
//! it is dropped. Problems live in `<state>/daemon/problems.json`, the one
//! source of truth for what a person has been told.

use crate::alerts::{
    AlertSeverity, SyncAlert, SyncAlertReason, SyncNoticeFields, BRANCH_DEFERRAL_ALERT,
    FOREIGN_BRIDGE_ALERT, MIRROR_BEHIND_ALERT, SYNC_RECOVERED,
};
use crate::registry::{DaemonNotificationConfig, NetworkNotificationMode};
use crate::supervisor::SupervisedSyncJob;
use crate::sync::DaemonSyncExecution;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use vulcan_app::sync::MirrorConfigCheck;
use vulcan_sync::{
    GitBranchPause, GitBranchPushOutcome, GitBranchSync, GitBranchSyncAction,
    GitDeviceBackupOutcome, GitMirrorOutcome, GitSyncPauseReason, SyncErrorCategory, SyncErrorKind,
    SyncJob, SyncJobState,
};

/// The problems file under `<state>/daemon/`.
pub const PROBLEMS_FILE: &str = "problems.json";
const PROBLEMS_VERSION: u32 = 1;
const MAX_PROBLEMS_BYTES: u64 = 1024 * 1024;
const MAX_PROBLEMS: usize = 512;
const MINUTE_MS: u64 = 60_000;
/// How long a shared device identity stays a problem after its last foreign
/// bridge.
pub const SHARED_IDENTITY_EXPIRY_MS: u64 = 24 * 60 * MINUTE_MS;
/// How recent an opening the ledger lacks must be to be enqueued again at
/// startup.
pub const REENQUEUE_WINDOW_MS: u64 = 10 * MINUTE_MS;
/// How long network notices wait for others like them, so one outage that
/// breaks several wikis (a forge restarting) is one notice, and so is its
/// end.
pub const NETWORK_GROUP_WINDOW_MS: u64 = 30_000;
/// The suffix of the synthetic notice id a problem seeded from retained jobs
/// carries: it counts as notified, never as news.
pub const SEEDED_SUFFIX: &str = ":seeded";
/// How often a notified problem still open is reminded.
pub const REMINDER_INTERVAL_MS: u64 = 24 * 60 * MINUTE_MS;
/// How long a fixed notice the ledger did not take waits before it is
/// offered again.
pub const FIXED_RETRY_MS: u64 = MINUTE_MS;

/// Who a problem is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProblemClass {
    /// Sync, or a part of it, stays stuck until a person acts.
    NeedsYou,
    /// Retryable and expected to heal, but it has not yet.
    Persisting,
    /// Needs nobody; logged only.
    Quiet,
}

impl ProblemClass {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs-you",
            Self::Persisting => "persisting",
            Self::Quiet => "quiet",
        }
    }
}

/// What a problem is about; its key names it in files and events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    BranchPaused,
    HeadMoved,
    GitOperation,
    PushRace,
    CaptureBusy,
    Network,
    Failure(SyncErrorCategory),
    Conflict,
    /// A pause without a typed reason (a status an older daemon retained).
    Paused,
    BranchDeferred,
    SharedIdentity,
    MirrorConfig(String),
    Mirror(String),
}

const CATEGORIES: [(SyncErrorCategory, &str); 12] = [
    (SyncErrorCategory::Configuration, "configuration"),
    (SyncErrorCategory::Authentication, "authentication"),
    (SyncErrorCategory::Network, "network"),
    (SyncErrorCategory::Repository, "repository"),
    (SyncErrorCategory::Conflict, "conflict"),
    (SyncErrorCategory::Cancelled, "cancelled"),
    (SyncErrorCategory::Busy, "busy"),
    (SyncErrorCategory::Invariant, "invariant"),
    (SyncErrorCategory::Io, "io"),
    (SyncErrorCategory::Observer, "observer"),
    (SyncErrorCategory::Unsupported, "unsupported"),
    (SyncErrorCategory::Unknown, "unknown"),
];

fn category_name(category: SyncErrorCategory) -> &'static str {
    CATEGORIES
        .iter()
        .find(|(known, _)| *known == category)
        .map_or("unknown", |(_, name)| name)
}

impl Cause {
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::BranchPaused => "branch-paused".to_string(),
            Self::HeadMoved => "head-moved".to_string(),
            Self::GitOperation => "git-operation".to_string(),
            Self::PushRace => "push-race".to_string(),
            Self::CaptureBusy => "capture-busy".to_string(),
            Self::Network => "network".to_string(),
            Self::Failure(category) => format!("failure:{}", category_name(*category)),
            Self::Conflict => "conflict".to_string(),
            Self::Paused => "paused".to_string(),
            Self::BranchDeferred => "branch-deferred".to_string(),
            Self::SharedIdentity => "shared-identity".to_string(),
            Self::MirrorConfig(name) => format!("mirror-config:{name}"),
            Self::Mirror(name) => format!("mirror:{name}"),
        }
    }

    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        let remote = |name: &str| {
            vulcan_sync::GitRemote::parse(name)
                .ok()
                .map(|remote| remote.as_str().to_string())
        };
        Some(match key {
            "branch-paused" => Self::BranchPaused,
            "head-moved" => Self::HeadMoved,
            "git-operation" => Self::GitOperation,
            "push-race" => Self::PushRace,
            "capture-busy" => Self::CaptureBusy,
            "network" => Self::Network,
            "conflict" => Self::Conflict,
            "paused" => Self::Paused,
            "branch-deferred" => Self::BranchDeferred,
            "shared-identity" => Self::SharedIdentity,
            _ => {
                if let Some(category) = key.strip_prefix("failure:") {
                    let category = CATEGORIES.iter().find(|(_, name)| *name == category)?.0;
                    Self::Failure(category)
                } else if let Some(name) = key.strip_prefix("mirror-config:") {
                    Self::MirrorConfig(remote(name)?)
                } else {
                    Self::Mirror(remote(key.strip_prefix("mirror:")?)?)
                }
            }
        })
    }

    /// Whether a succeeded job of the wiki shows the cause has gone.
    fn resolved_by_success(&self) -> bool {
        matches!(
            self,
            Self::Failure(_)
                | Self::CaptureBusy
                | Self::Network
                | Self::Conflict
                | Self::HeadMoved
                | Self::GitOperation
                | Self::PushRace
                | Self::Paused
        )
    }

    /// The event name of the notice that opens a problem of this cause.
    #[must_use]
    pub fn event(&self) -> &'static str {
        match self {
            Self::Failure(_) | Self::Network | Self::CaptureBusy | Self::PushRace => "sync_failed",
            Self::Conflict => "sync_conflicted",
            Self::HeadMoved | Self::GitOperation | Self::Paused => "sync_paused",
            Self::BranchPaused => "sync_branch_paused",
            Self::BranchDeferred => "sync_branch_deferred",
            Self::SharedIdentity => "sync_device_identity_shared",
            Self::Mirror(_) | Self::MirrorConfig(_) => "sync_mirror_behind",
        }
    }

    fn reason(&self) -> Option<SyncAlertReason> {
        match self {
            Self::BranchPaused => Some(SyncAlertReason::BranchPaused),
            Self::BranchDeferred => Some(SyncAlertReason::BranchDeferred),
            Self::SharedIdentity => Some(SyncAlertReason::SharedDeviceIdentity),
            Self::Mirror(_) | Self::MirrorConfig(_) => Some(SyncAlertReason::MirrorBehind),
            _ => None,
        }
    }
}

/// One open problem of one wiki.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// A ULID made when the problem opened; notice ids start with it.
    pub id: String,
    pub wiki_id: String,
    /// The cause key (`branch-paused`, `failure:repository`, `mirror:<name>`).
    pub cause: String,
    pub class: ProblemClass,
    pub opened_unix_ms: u64,
    pub last_failed_unix_ms: u64,
    pub failing_cycles: u32,
    /// The id of the notice that opened it, once recorded for delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reminded_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reminders: u32,
    /// The newest one-line detail, redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample: Option<String>,
    /// The latest job that showed the problem.
    pub latest_job_id: String,
    pub state: SyncJobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<SyncErrorCategory>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_pause: Option<GitBranchPause>,
    /// Whether sync stopped (as opposed to going on without one part).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// What the mirror's last push did, for a `mirror:<name>` problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_outcome: Option<GitMirrorOutcome>,
    /// For a resolved problem whose fixed notice the ledger has not taken
    /// yet, when that notice was last offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_unix_ms: Option<u64>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &u32.
const fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Problem {
    /// The parsed cause; problems with unknown causes never load.
    #[must_use]
    pub fn cause(&self) -> Cause {
        Cause::parse(&self.cause).unwrap_or(Cause::Paused)
    }

    #[must_use]
    pub fn severity(&self) -> AlertSeverity {
        if self.class == ProblemClass::NeedsYou && self.stopped {
            AlertSeverity::Error
        } else {
            AlertSeverity::Warning
        }
    }

    fn seeded(&self) -> bool {
        self.notified
            .as_deref()
            .is_some_and(|id| id.ends_with(SEEDED_SUFFIX))
    }
}

/// How the tracker decides what is news.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticePolicy {
    /// How long a `persisting` problem must last before it notifies.
    pub transient_ms: u64,
    pub reminders: bool,
    pub network_mode: NetworkNotificationMode,
    pub network_failure_count: u32,
    pub network_failure_minutes: u32,
}

impl NoticePolicy {
    #[must_use]
    pub fn from_config(config: &DaemonNotificationConfig) -> Self {
        Self {
            transient_ms: u64::from(config.transient_minutes) * MINUTE_MS,
            reminders: config.reminders,
            network_mode: config.network_mode,
            network_failure_count: config.network_failure_count,
            network_failure_minutes: config.network_failure_minutes,
        }
    }
}

impl Default for NoticePolicy {
    fn default() -> Self {
        Self::from_config(&DaemonNotificationConfig::default())
    }
}

/// Which notice of a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Opened,
    Reminder(u32),
    Fixed,
}

/// One problem a notice speaks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeMember {
    pub problem_id: String,
    pub wiki_id: String,
    pub cause: String,
    /// For a fixed notice, the id of the notice that opened the problem.
    pub opening: Option<String>,
}

/// A notice ready to be recorded for delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNotice {
    pub alert: SyncAlert,
    pub kind: NoticeKind,
    pub members: Vec<NoticeMember>,
}

impl PendingNotice {
    /// The notice id.
    #[must_use]
    pub fn id(&self) -> &str {
        self.alert.notice.notice_id.as_deref().unwrap_or_default()
    }

    /// One notice for several of the same event, as one network outage of
    /// several wikis is; it carries the first member's id.
    fn combine(mut notices: Vec<Self>) -> Self {
        notices.sort_by(|left, right| left.alert.wiki_id.cmp(&right.alert.wiki_id));
        let members = notices
            .iter()
            .flat_map(|notice| notice.members.clone())
            .collect::<Vec<_>>();
        let kind = notices[0].kind;
        let closes = (kind == NoticeKind::Fixed).then(|| {
            let mut closes = notices
                .iter()
                .flat_map(|notice| notice.alert.notice.closes.clone().unwrap_or_default())
                .collect::<Vec<_>>();
            closes.sort();
            closes.dedup();
            closes
        });
        let mut alert =
            SyncAlert::combine(notices.into_iter().map(|notice| notice.alert).collect());
        alert.notice.closes = closes;
        Self {
            alert,
            kind,
            members,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ProblemsFile {
    version: u32,
    problems: Vec<Problem>,
    /// Resolved problems whose fixed notice is not recorded yet: kept until
    /// it is, so a ledger error loses no fixed notice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fixed: Vec<Problem>,
}

/// What failed in one cycle.
#[derive(Debug, Clone)]
struct Failing {
    cause: Cause,
    class: ProblemClass,
    stopped: bool,
    sample: Option<String>,
}

/// The open problems of every wiki and the notices they are owed.
#[derive(Debug)]
pub struct ProblemTracker {
    path: Option<PathBuf>,
    policy: NoticePolicy,
    machine: String,
    problems: Vec<Problem>,
    /// Resolved problems whose fixed notice the ledger has not taken.
    fixed: Vec<Problem>,
    /// What `problems.json` was last written or read as, so an unchanged
    /// state is not written again.
    persisted: Option<Vec<u8>>,
    /// Foreign bridges of each wiki's device backup in this daemon run.
    foreign_bridges: BTreeMap<String, u32>,
    /// Network notices waiting for [`NETWORK_GROUP_WINDOW_MS`], and since
    /// when.
    batch: Vec<PendingNotice>,
    batch_since: Option<u64>,
    /// Wikis whose sync is paused by request: their problems are kept but
    /// not reminded.
    paused: BTreeSet<String>,
}

impl ProblemTracker {
    /// A tracker with no problems that persists nothing.
    #[must_use]
    pub fn in_memory(policy: NoticePolicy, machine: impl Into<String>) -> Self {
        Self {
            path: None,
            policy,
            machine: machine.into(),
            problems: Vec::new(),
            fixed: Vec::new(),
            persisted: None,
            foreign_bridges: BTreeMap::new(),
            batch: Vec::new(),
            batch_since: None,
            paused: BTreeSet::new(),
        }
    }

    /// Names the wikis whose sync is paused by request.
    pub fn set_paused(&mut self, paused: BTreeSet<String>) {
        self.paused = paused;
    }

    /// The problems under `state_root`, or, when the file is missing or
    /// unreadable, problems seeded from the retained jobs: a seeded
    /// needs-you problem counts as notified, never as news, and a seeded
    /// persisting one opens now, unnotified. Problems of wikis
    /// `registered` does not name are dropped.
    #[must_use]
    pub fn load(
        state_root: &Path,
        policy: NoticePolicy,
        machine: impl Into<String>,
        retained: &[SupervisedSyncJob],
        registered: Option<&BTreeSet<String>>,
        now_ms: u64,
    ) -> Self {
        let path = state_root.join("daemon").join(PROBLEMS_FILE);
        let mut tracker = Self::in_memory(policy, machine);
        tracker.path = Some(path.clone());
        match read_problems(&path) {
            Ok(Some(file)) => {
                tracker.problems = file.problems;
                tracker.fixed = file.fixed;
                tracker.persisted = tracker.serialized().ok();
            }
            Ok(None) => tracker.seed(retained, now_ms),
            Err(error) => {
                eprintln!(
                    "level=warning event=sync_problems_unreadable path={}; seeding from retained jobs: {error}",
                    path.display()
                );
                tracker.seed(retained, now_ms);
            }
        }
        if let Some(registered) = registered {
            tracker.prune(registered);
        }
        tracker.persist();
        tracker
    }

    #[must_use]
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    #[must_use]
    pub fn policy(&self) -> &NoticePolicy {
        &self.policy
    }

    /// Seeds problems from the newest finished job of each wiki.
    fn seed(&mut self, retained: &[SupervisedSyncJob], now_ms: u64) {
        let mut latest = BTreeMap::new();
        for retained in retained {
            if matches!(
                retained.job.state,
                SyncJobState::Queued | SyncJobState::Running
            ) {
                continue;
            }
            if let Some(wiki) = retained.job.wiki_id.clone() {
                latest.insert(wiki, &retained.job);
            }
        }
        for (wiki, job) in latest {
            if SyncAlert::from_job(job).is_none() {
                continue;
            }
            for failing in failing_causes(job, None, None) {
                let id = ulid::Ulid::new().to_string();
                // Only what needs someone was surely notified by the daemon
                // that retained the job; a persisting problem starts its
                // streak again, opened now.
                let notified = failing.class == ProblemClass::NeedsYou;
                self.problems.push(Problem {
                    notified: notified.then(|| format!("{id}{SEEDED_SUFFIX}")),
                    notified_unix_ms: notified.then_some(now_ms),
                    ..new_problem(id, &wiki, job, &failing, now_ms)
                });
            }
        }
    }

    /// Drops, silently, the problems of wikis no longer registered.
    pub fn prune(&mut self, registered: &BTreeSet<String>) {
        let before = self.problems.len() + self.fixed.len();
        self.problems
            .retain(|problem| registered.contains(&problem.wiki_id));
        self.fixed
            .retain(|problem| registered.contains(&problem.wiki_id));
        if self.problems.len() + self.fixed.len() != before {
            let open = self
                .problems
                .iter()
                .map(|problem| problem.id.clone())
                .collect::<BTreeSet<_>>();
            for notice in &mut self.batch {
                notice
                    .members
                    .retain(|member| member.opening.is_some() || open.contains(&member.problem_id));
            }
            self.batch.retain(|notice| !notice.members.is_empty());
            self.foreign_bridges
                .retain(|wiki, _| registered.contains(wiki));
            self.persist();
        }
    }

    /// Takes in one finished job and returns the notices it makes due now.
    /// Network notices wait in the group batch; [`Self::due`] releases them.
    pub fn observe(
        &mut self,
        execution: &DaemonSyncExecution,
        mirrors: Option<&MirrorConfigCheck>,
        now_ms: u64,
    ) -> Vec<PendingNotice> {
        let lane = execution
            .report
            .as_ref()
            .and_then(|report| report.sync.branch.as_ref());
        let foreign = execution
            .report
            .as_ref()
            .and_then(|report| report.sync.device_backup.as_ref())
            .is_some_and(|backup| {
                backup.outcome == GitDeviceBackupOutcome::Bridged && backup.foreign_history
            });
        self.observe_job(&execution.job.job, lane, foreign, mirrors, now_ms)
    }

    /// [`Self::observe`] from the parts of an execution that matter: the
    /// job, its branch lane, and whether its device backup bridged another
    /// checkout's history.
    pub fn observe_job(
        &mut self,
        job: &SyncJob,
        lane: Option<&GitBranchSync>,
        foreign: bool,
        mirrors: Option<&MirrorConfigCheck>,
        now_ms: u64,
    ) -> Vec<PendingNotice> {
        let mut notices = self.expire(now_ms);
        let Some(wiki) = job.wiki_id.clone() else {
            return notices;
        };
        // A pause someone asked for, a background-policy hold, or a
        // cancelled job says nothing about the wiki's problems.
        if crate::alerts::held_back(job)
            || matches!(
                job.state,
                SyncJobState::Cancelled | SyncJobState::Queued | SyncJobState::Running
            )
        {
            return notices;
        }
        let mut failing = failing_causes(job, lane, mirrors);
        if foreign {
            let open = self.find(&wiki, &Cause::SharedIdentity.key()).is_some();
            let count = self.foreign_bridges.entry(wiki.clone()).or_default();
            *count = count.saturating_add(1);
            if *count >= FOREIGN_BRIDGE_ALERT || open {
                failing.push(Failing {
                    cause: Cause::SharedIdentity,
                    class: ProblemClass::NeedsYou,
                    stopped: false,
                    sample: None,
                });
            }
        }
        let failing_keys = failing
            .iter()
            .map(|failing| failing.cause.key())
            .collect::<BTreeSet<_>>();
        notices.extend(self.settle_absent(&wiki, &failing_keys, job, lane, mirrors, now_ms));
        for failing in failing {
            let key = failing.cause.key();
            let failing_cause = failing.cause.clone();
            let position = if let Some(position) = self.position(&wiki, &key) {
                let problem = &mut self.problems[position];
                problem.last_failed_unix_ms = now_ms;
                problem.failing_cycles = problem.failing_cycles.saturating_add(1);
                problem.class = failing.class;
                problem.stopped = failing.stopped;
                if failing.sample.is_some() {
                    problem.sample = failing.sample;
                }
                problem.latest_job_id.clone_from(&job.id);
                problem.state = job.state;
                problem.category = job.error.as_ref().map(|error| error.category);
                problem.retryable = job.error.as_ref().is_some_and(|error| error.retryable);
                if let Some(pause) = branch_pause(job, lane) {
                    problem.branch_pause = Some(pause);
                }
                position
            } else {
                if self.problems.len() >= MAX_PROBLEMS {
                    continue;
                }
                let id = ulid::Ulid::new().to_string();
                self.problems
                    .push(new_problem(id, &wiki, job, &failing, now_ms));
                if let Some(pause) = branch_pause(job, lane) {
                    self.problems.last_mut().expect("pushed").branch_pause = Some(pause);
                }
                self.problems.len() - 1
            };
            if let Cause::Mirror(name) = &failing_cause {
                if let Some(outcome) = lane
                    .and_then(|lane| {
                        lane.mirrors
                            .iter()
                            .find(|mirror| mirror.remote.as_str() == name)
                    })
                    .and_then(vulcan_sync::GitMirrorPush::problem)
                    .map(|(outcome, _)| outcome)
                {
                    self.problems[position].mirror_outcome = Some(outcome);
                }
            }
            if self.due_on_job(&self.problems[position]) {
                let notice = self.notice(&self.problems[position], NoticeKind::Opened, now_ms);
                if self.problems[position].cause == Cause::Network.key() {
                    self.hold(notice, now_ms);
                } else {
                    notices.push(notice);
                }
            }
        }
        self.persist();
        notices
    }

    /// Resolves, or breaks the streak of, the open problems of `wiki` that
    /// `job` does not show.
    fn settle_absent(
        &mut self,
        wiki: &str,
        failing_keys: &BTreeSet<String>,
        job: &SyncJob,
        lane: Option<&GitBranchSync>,
        mirrors: Option<&MirrorConfigCheck>,
        now_ms: u64,
    ) -> Vec<PendingNotice> {
        let mut notices = Vec::new();
        // A job that got past a cause's stage is evidence against it, also
        // when it ends in another failure or a pause: a job with a report
        // ran its whole cycle (past capture and the remote), and a network
        // failure got past capture.
        let reported = job.status.is_some();
        let past_capture = reported
            || job
                .error
                .as_ref()
                .is_some_and(|error| error.category == SyncErrorCategory::Network);
        let mut index = 0;
        while index < self.problems.len() {
            let problem = &self.problems[index];
            if problem.wiki_id != *wiki || failing_keys.contains(&problem.cause) {
                index += 1;
                continue;
            }
            let cause = problem.cause();
            let evidence_against = problem.class == ProblemClass::Persisting
                && cause.resolved_by_success()
                && (reported || (cause == Cause::CaptureBusy && past_capture));
            if resolves(&cause, job, lane, mirrors) || (cause == Cause::Network && reported) {
                let mut problem = self.problems.remove(index);
                problem.latest_job_id.clone_from(&job.id);
                problem.state = job.state;
                notices.extend(self.resolve(problem, now_ms));
            } else if evidence_against && problem.notified.is_none() {
                // Its streak is broken before anyone heard of it.
                let problem = self.problems.remove(index);
                notices.extend(self.resolve(problem, now_ms));
            } else if evidence_against {
                // Told about, it stays open until sync works again; only
                // its streak starts over.
                self.problems[index].failing_cycles = 0;
                index += 1;
            } else {
                index += 1;
            }
        }
        notices
    }

    /// Notices whose time has come without a job: network failures that
    /// crossed their duration, problems that expired, and the group batch
    /// once it is older than [`NETWORK_GROUP_WINDOW_MS`].
    pub fn due(&mut self, now_ms: u64) -> Vec<PendingNotice> {
        let mut notices = self.expire(now_ms);
        notices.extend(self.reminders(now_ms));
        notices.extend(self.unrecorded_fixed(now_ms));
        if self.policy.network_mode == NetworkNotificationMode::Duration {
            let deadline = u64::from(self.policy.network_failure_minutes) * MINUTE_MS;
            let crossed = self
                .problems
                .iter()
                .filter(|problem| {
                    problem.cause == Cause::Network.key()
                        && problem.notified.is_none()
                        && !self.batched(&problem.id)
                        && now_ms.saturating_sub(problem.opened_unix_ms) >= deadline
                })
                .map(|problem| self.notice(problem, NoticeKind::Opened, now_ms))
                .collect::<Vec<_>>();
            for notice in crossed {
                self.hold(notice, now_ms);
            }
        }
        if let Some(since) = self.batch_since {
            if now_ms.saturating_sub(since) >= NETWORK_GROUP_WINDOW_MS {
                self.batch_since = None;
                let mut by_event: BTreeMap<String, Vec<PendingNotice>> = BTreeMap::new();
                for notice in std::mem::take(&mut self.batch) {
                    by_event
                        .entry(notice.alert.event.clone())
                        .or_default()
                        .push(notice);
                }
                notices.extend(by_event.into_values().map(PendingNotice::combine));
            }
        }
        notices
    }

    /// The reminders due: a notified problem still open is reminded every
    /// [`REMINDER_INTERVAL_MS`] from its last notice, unless reminders are
    /// off or its wiki is paused by request. The problems one notice opened
    /// (one network outage of several wikis) are reminded in one.
    fn reminders(&self, now_ms: u64) -> Vec<PendingNotice> {
        if !self.policy.reminders {
            return Vec::new();
        }
        let mut by_opening: BTreeMap<String, Vec<PendingNotice>> = BTreeMap::new();
        for notice in self.single_reminders(now_ms) {
            let opening = notice.members[0].opening.clone().unwrap_or_default();
            by_opening.entry(opening).or_default().push(notice);
        }
        by_opening
            .into_values()
            .map(|notices| {
                if notices.len() == 1 {
                    notices.into_iter().next().expect("one")
                } else {
                    PendingNotice::combine(notices)
                }
            })
            .collect()
    }

    fn single_reminders(&self, now_ms: u64) -> Vec<PendingNotice> {
        self.problems
            .iter()
            .filter(|problem| !self.paused.contains(&problem.wiki_id))
            // Network notices are ignored altogether, reminders too.
            .filter(|problem| {
                self.policy.network_mode != NetworkNotificationMode::Ignore
                    || problem.cause != Cause::Network.key()
            })
            .filter_map(|problem| {
                problem.notified.as_ref()?;
                let last = problem.last_reminded_unix_ms.or(problem.notified_unix_ms)?;
                (now_ms.saturating_sub(last) >= REMINDER_INTERVAL_MS).then(|| {
                    self.notice(
                        problem,
                        NoticeKind::Reminder(problem.reminders.saturating_add(1)),
                        now_ms,
                    )
                })
            })
            .collect()
    }

    /// The fixed notices offered at least [`FIXED_RETRY_MS`] ago that the
    /// ledger has not taken, offered again.
    fn unrecorded_fixed(&mut self, now_ms: u64) -> Vec<PendingNotice> {
        let mut notices = Vec::new();
        for index in 0..self.fixed.len() {
            let problem = &self.fixed[index];
            let offered = problem.fixed_unix_ms.unwrap_or_default();
            if self.batched_fixed(&problem.id) || now_ms.saturating_sub(offered) < FIXED_RETRY_MS {
                continue;
            }
            notices.push(self.notice(problem, NoticeKind::Fixed, now_ms));
            self.fixed[index].fixed_unix_ms = Some(now_ms);
        }
        notices
    }

    /// Records that `notice` was written to the delivery ledger (or that no
    /// sink wants it): an opening becomes each member's `notified`, and a
    /// fixed notice lets its resolved problems go. Call it only after the ledger
    /// write, so a crash between the two loses no notice.
    pub fn commit(&mut self, notice: &PendingNotice, now_ms: u64) {
        let id = notice.id().to_string();
        let mut changed = false;
        if notice.kind == NoticeKind::Fixed {
            let before = self.fixed.len();
            self.fixed.retain(|problem| {
                !notice
                    .members
                    .iter()
                    .any(|member| member.problem_id == problem.id)
            });
            changed = self.fixed.len() != before;
        }
        for member in &notice.members {
            let Some(problem) = self
                .problems
                .iter_mut()
                .find(|problem| problem.id == member.problem_id)
            else {
                continue;
            };
            match notice.kind {
                NoticeKind::Opened => {
                    problem.notified = Some(id.clone());
                    problem.notified_unix_ms = Some(now_ms);
                }
                NoticeKind::Reminder(number) => {
                    problem.reminders = number;
                    problem.last_reminded_unix_ms = Some(now_ms);
                }
                NoticeKind::Fixed => {}
            }
            changed = true;
        }
        if changed {
            self.persist();
        }
    }

    /// The openings set in the last [`REENQUEUE_WINDOW_MS`] that the ledger
    /// does not hold (`recorded` says whether it does): a crash between the
    /// ledger write and `notified` loses no notice and repeats at most one.
    #[must_use]
    pub fn unrecorded_openings(
        &self,
        now_ms: u64,
        recorded: impl Fn(&str) -> bool,
    ) -> Vec<PendingNotice> {
        let mut groups: BTreeMap<String, Vec<PendingNotice>> = BTreeMap::new();
        for problem in &self.problems {
            let (Some(id), Some(at)) = (problem.notified.as_deref(), problem.notified_unix_ms)
            else {
                continue;
            };
            if problem.seeded() || now_ms.saturating_sub(at) > REENQUEUE_WINDOW_MS || recorded(id) {
                continue;
            }
            let mut notice = self.notice(problem, NoticeKind::Opened, now_ms);
            notice.alert.notice.notice_id = Some(id.to_string());
            groups.entry(id.to_string()).or_default().push(notice);
        }
        groups
            .into_iter()
            .map(|(id, notices)| {
                let mut combined = PendingNotice::combine(notices);
                combined.alert.notice.notice_id = Some(id);
                combined
            })
            .collect()
    }

    /// The opening ids of open problems, which the ledger never trims.
    #[must_use]
    pub fn protected_ids(&self) -> BTreeSet<String> {
        self.problems
            .iter()
            .chain(&self.fixed)
            .filter_map(|problem| problem.notified.clone())
            .collect()
    }

    fn find(&self, wiki: &str, cause: &str) -> Option<&Problem> {
        self.problems
            .iter()
            .find(|problem| problem.wiki_id == wiki && problem.cause == cause)
    }

    fn position(&self, wiki: &str, cause: &str) -> Option<usize> {
        self.problems
            .iter()
            .position(|problem| problem.wiki_id == wiki && problem.cause == cause)
    }

    fn batched(&self, problem_id: &str) -> bool {
        self.batch.iter().any(|notice| {
            notice.kind == NoticeKind::Opened
                && notice
                    .members
                    .iter()
                    .any(|member| member.problem_id == problem_id)
        })
    }

    fn batched_fixed(&self, problem_id: &str) -> bool {
        self.batch.iter().any(|notice| {
            notice.kind == NoticeKind::Fixed
                && notice
                    .members
                    .iter()
                    .any(|member| member.problem_id == problem_id)
        })
    }

    fn hold(&mut self, notice: PendingNotice, now_ms: u64) {
        self.batch.push(notice);
        self.batch_since.get_or_insert(now_ms);
    }

    /// Whether the job that left `problem` as it is makes it news.
    fn due_on_job(&self, problem: &Problem) -> bool {
        if problem.notified.is_some() || self.batched(&problem.id) {
            return false;
        }
        let lasted = problem
            .last_failed_unix_ms
            .saturating_sub(problem.opened_unix_ms);
        match problem.cause() {
            Cause::Network => match self.policy.network_mode {
                NetworkNotificationMode::Immediate => true,
                NetworkNotificationMode::Count => {
                    problem.failing_cycles >= self.policy.network_failure_count
                }
                // Duration notices come from the tick; ignored ones never.
                NetworkNotificationMode::Duration | NetworkNotificationMode::Ignore => false,
            },
            Cause::BranchDeferred => lasted >= duration_ms(BRANCH_DEFERRAL_ALERT),
            // Configuration read mid-edit can be wrong for one cycle.
            Cause::MirrorConfig(_) => problem.failing_cycles >= 2,
            Cause::Mirror(_) => {
                problem.failing_cycles >= 2 && lasted >= duration_ms(MIRROR_BEHIND_ALERT)
            }
            _ => match problem.class {
                ProblemClass::NeedsYou => true,
                ProblemClass::Persisting => {
                    problem.failing_cycles >= 2 && lasted >= self.policy.transient_ms
                }
                ProblemClass::Quiet => false,
            },
        }
    }

    /// Ends a problem: a notified one owes a fixed notice; one still
    /// waiting in the batch is withdrawn; any other is dropped.
    fn resolve(&mut self, mut problem: Problem, now_ms: u64) -> Vec<PendingNotice> {
        let before = self.batch.len();
        for notice in &mut self.batch {
            if notice.kind == NoticeKind::Opened {
                notice
                    .members
                    .retain(|member| member.problem_id != problem.id);
            }
        }
        self.batch.retain(|notice| !notice.members.is_empty());
        if self.batch.is_empty() {
            self.batch_since = None;
        }
        if problem.notified.is_none() || self.batch.len() != before {
            return Vec::new();
        }
        problem.last_failed_unix_ms = problem.last_failed_unix_ms.max(problem.opened_unix_ms);
        let notice = self.notice(&problem, NoticeKind::Fixed, now_ms);
        problem.fixed_unix_ms = Some(now_ms);
        self.fixed.retain(|fixed| fixed.id != problem.id);
        if self.fixed.len() >= MAX_PROBLEMS {
            self.fixed.remove(0);
        }
        let network = problem.cause == Cause::Network.key();
        self.fixed.push(problem);
        if network {
            self.hold(notice, now_ms);
            Vec::new()
        } else {
            vec![notice]
        }
    }

    /// Resolves problems that end with time: a shared identity 24 hours
    /// after its last foreign bridge.
    fn expire(&mut self, now_ms: u64) -> Vec<PendingNotice> {
        let mut notices = Vec::new();
        let mut index = 0;
        while index < self.problems.len() {
            let problem = &self.problems[index];
            if problem.cause == Cause::SharedIdentity.key()
                && now_ms.saturating_sub(problem.last_failed_unix_ms) >= SHARED_IDENTITY_EXPIRY_MS
            {
                let problem = self.problems.remove(index);
                self.foreign_bridges.remove(&problem.wiki_id);
                notices.extend(self.resolve(problem, now_ms));
            } else {
                index += 1;
            }
        }
        if !notices.is_empty() {
            self.persist();
        }
        notices
    }

    /// The notice of `kind` for `problem`.
    fn notice(&self, problem: &Problem, kind: NoticeKind, now_ms: u64) -> PendingNotice {
        let cause = problem.cause();
        let (event, severity, suffix) = match kind {
            NoticeKind::Opened => (cause.event(), problem.severity(), "opened".to_string()),
            NoticeKind::Reminder(number) => (
                crate::alerts::SYNC_REMINDER,
                problem.severity(),
                format!("reminder-{number}"),
            ),
            NoticeKind::Fixed => (SYNC_RECOVERED, AlertSeverity::Info, "fixed".to_string()),
        };
        let fixed = kind == NoticeKind::Fixed;
        let alert = SyncAlert {
            version: 1,
            event: event.to_string(),
            severity,
            job_id: problem.latest_job_id.clone(),
            wiki_id: problem.wiki_id.clone(),
            // A fixed notice reports the state sync is in again, whatever
            // the job that showed it ended in.
            state: if fixed {
                SyncJobState::Succeeded
            } else {
                problem.state
            },
            category: if fixed { None } else { problem.category },
            retryable: !fixed && problem.retryable,
            reason: if fixed { None } else { cause.reason() },
            branch_pause: if fixed { None } else { problem.branch_pause },
            detail: if fixed { None } else { problem.sample.clone() },
            wikis: Vec::new(),
            notice: SyncNoticeFields {
                notice_id: Some(format!("{}:{suffix}", problem.id)),
                class: Some(problem.class),
                cause: Some(problem.cause.clone()),
                machine: Some(self.machine.clone()),
                opened_unix_seconds: Some(problem.opened_unix_ms / 1000),
                failing_cycles: Some(problem.failing_cycles),
                // How long the problem has lasted; the spec asks for it on
                // fixed notices, and openings and reminders say it too.
                duration_seconds: Some(now_ms.saturating_sub(problem.opened_unix_ms) / 1000),
                reminder: match kind {
                    NoticeKind::Reminder(number) => Some(number),
                    _ => None,
                },
                mirror_outcome: if fixed { None } else { problem.mirror_outcome },
                closes: fixed.then(|| self.closed_keys(problem)),
            },
        };
        PendingNotice {
            alert,
            kind,
            members: vec![NoticeMember {
                problem_id: problem.id.clone(),
                wiki_id: problem.wiki_id.clone(),
                cause: problem.cause.clone(),
                // What the notice follows up on: the opening it fixes or
                // reminds of.
                opening: if kind == NoticeKind::Opened {
                    None
                } else {
                    problem.notified.clone()
                },
            }],
        }
    }

    /// The keys the fix of `problem` (no longer among the open problems)
    /// closes: its own id and its opening's problem key, each unless an
    /// open problem is still known under it (its id, or the key of the
    /// notice that told of it).
    fn closed_keys(&self, problem: &Problem) -> Vec<String> {
        let mut keys = std::iter::once(problem.id.clone())
            .chain(notified_key(problem))
            .collect::<Vec<_>>();
        keys.sort();
        keys.dedup();
        keys.retain(|key| {
            !self.problems.iter().any(|open| {
                open.id != problem.id
                    && (open.id == *key || notified_key(open).as_deref() == Some(key.as_str()))
            })
        });
        keys
    }

    fn serialized(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec_pretty(&ProblemsFile {
            version: PROBLEMS_VERSION,
            problems: self.problems.clone(),
            fixed: self.fixed.clone(),
        })
    }

    /// Writes `problems.json`, unless it already holds what would be
    /// written.
    fn persist(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let result = self
            .serialized()
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                if self.persisted.as_ref() == Some(&bytes) {
                    return Ok(());
                }
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                vulcan_core::durable::replace(
                    &path,
                    &bytes,
                    vulcan_core::durable::Durability::Full,
                )?;
                self.persisted = Some(bytes);
                Ok(())
            });
        if let Err(error) = result {
            eprintln!(
                "level=warning event=sync_problems_write_failed path={}; {error}",
                path.display()
            );
        }
    }
}

fn duration_ms(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn new_problem(id: String, wiki: &str, job: &SyncJob, failing: &Failing, now_ms: u64) -> Problem {
    Problem {
        id,
        wiki_id: wiki.to_string(),
        cause: failing.cause.key(),
        class: failing.class,
        opened_unix_ms: now_ms,
        last_failed_unix_ms: now_ms,
        failing_cycles: 1,
        notified: None,
        notified_unix_ms: None,
        last_reminded_unix_ms: None,
        reminders: 0,
        sample: failing.sample.clone(),
        latest_job_id: job.id.clone(),
        state: job.state,
        category: job.error.as_ref().map(|error| error.category),
        retryable: job.error.as_ref().is_some_and(|error| error.retryable),
        branch_pause: branch_pause(job, None),
        stopped: failing.stopped,
        mirror_outcome: None,
        fixed_unix_ms: None,
    }
}

fn branch_pause(job: &SyncJob, lane: Option<&GitBranchSync>) -> Option<GitBranchPause> {
    lane.and_then(|lane| lane.pause).or_else(|| {
        job.status
            .as_ref()
            .and_then(|status| status.pause.as_ref())
            .and_then(|pause| pause.branch_pause)
    })
}

/// The causes one finished job shows, classified by typed fields only.
fn failing_causes(
    job: &SyncJob,
    lane: Option<&GitBranchSync>,
    mirrors: Option<&MirrorConfigCheck>,
) -> Vec<Failing> {
    let mut failing = job_causes(job, lane);
    lane_causes(job, lane, mirrors, &mut failing);
    failing
}

/// The cause the job's own outcome shows: its failure, conflict, or pause.
fn job_causes(job: &SyncJob, lane: Option<&GitBranchSync>) -> Vec<Failing> {
    let mut failing = Vec::new();
    let sample = crate::alerts::job_detail(job);
    match job.state {
        SyncJobState::Failed => {
            let error = job.error.as_ref();
            let category = error.map_or(SyncErrorCategory::Unknown, |error| error.category);
            let retryable = error.is_some_and(|error| error.retryable);
            let push_race = lane.is_some_and(|lane| {
                lane.action != GitBranchSyncAction::Failed
                    && lane.push_outcome == Some(GitBranchPushOutcome::RemoteAdvanced)
            });
            let (cause, class) =
                if error.and_then(|error| error.kind) == Some(SyncErrorKind::WorktreeChanged) {
                    (Cause::CaptureBusy, ProblemClass::Persisting)
                } else if category == SyncErrorCategory::Network {
                    (Cause::Network, ProblemClass::Persisting)
                } else if push_race {
                    (Cause::PushRace, ProblemClass::Persisting)
                } else if retryable {
                    (Cause::Failure(category), ProblemClass::Persisting)
                } else {
                    (Cause::Failure(category), ProblemClass::NeedsYou)
                };
            failing.push(Failing {
                stopped: class == ProblemClass::NeedsYou,
                cause,
                class,
                sample: sample.clone(),
            });
        }
        SyncJobState::Conflicted => failing.push(Failing {
            cause: Cause::Conflict,
            class: ProblemClass::NeedsYou,
            stopped: true,
            sample: sample.clone(),
        }),
        SyncJobState::Paused => {
            let typed = job.status.as_ref().and_then(|status| status.pause.as_ref());
            let (cause, class) = match typed.map(|pause| pause.reason) {
                Some(GitSyncPauseReason::BranchPaused) => {
                    (Cause::BranchPaused, ProblemClass::NeedsYou)
                }
                Some(GitSyncPauseReason::HeadMoved) => (Cause::HeadMoved, ProblemClass::Persisting),
                Some(GitSyncPauseReason::OperationInProgress) => {
                    (Cause::GitOperation, ProblemClass::Persisting)
                }
                None if crate::alerts::job_branch_paused(job) => {
                    (Cause::BranchPaused, ProblemClass::NeedsYou)
                }
                None => (Cause::Paused, ProblemClass::Persisting),
            };
            failing.push(Failing {
                stopped: class == ProblemClass::NeedsYou,
                cause,
                class,
                sample: sample.clone(),
            });
        }
        _ => {}
    }
    failing
}

/// The causes the branch lane and the mirror check show, beside the job's.
fn lane_causes(
    job: &SyncJob,
    lane: Option<&GitBranchSync>,
    mirrors: Option<&MirrorConfigCheck>,
    failing: &mut Vec<Failing>,
) {
    if let Some(lane) = lane {
        if lane.action == GitBranchSyncAction::Paused
            && !failing.iter().any(|f| f.cause == Cause::BranchPaused)
        {
            failing.push(Failing {
                cause: Cause::BranchPaused,
                class: ProblemClass::NeedsYou,
                stopped: true,
                sample: lane.detail.clone(),
            });
        }
        if lane.action == GitBranchSyncAction::Deferred {
            failing.push(Failing {
                cause: Cause::BranchDeferred,
                class: ProblemClass::NeedsYou,
                stopped: false,
                sample: lane.detail.clone(),
            });
        }
    }
    let misconfigured = mirror_config_issues(lane, mirrors).map_or_default(|issues| {
        issues
            .iter()
            .map(|issue| (issue.remote.as_str().to_string(), issue.problem))
            .collect::<BTreeMap<_, _>>()
    });
    for (name, problem) in &misconfigured {
        failing.push(Failing {
            cause: Cause::MirrorConfig(name.clone()),
            class: ProblemClass::NeedsYou,
            stopped: false,
            sample: Some(
                match problem {
                    vulcan_sync::GitMirrorConfigProblem::PrimaryRemote => {
                        crate::notice_text::MIRROR_IS_PRIMARY
                    }
                    vulcan_sync::GitMirrorConfigProblem::MissingRemote => {
                        crate::notice_text::MIRROR_MISSING
                    }
                }
                .to_string(),
            ),
        });
    }
    for mirror in lane.map_or(&[][..], |lane| lane.mirrors.as_slice()) {
        let name = mirror.remote.as_str();
        // The branch, the device backup, or the tags: any part that failed
        // or was refused keeps the mirror behind.
        let Some((_, detail)) = mirror.problem() else {
            continue;
        };
        if misconfigured.contains_key(name) {
            continue;
        }
        failing.push(Failing {
            cause: Cause::Mirror(name.to_string()),
            class: ProblemClass::Persisting,
            stopped: false,
            sample: detail
                .map(|detail| vulcan_app::sync_failures::summarize_error(detail, Some(&job.vault))),
        });
    }
}

/// The mirrors that cannot be mirrored as configured: the branch lane's
/// check, made against the branch's real upstream remote, when the lane
/// ran, else the daemon's own check against the configured remote.
fn mirror_config_issues<'a>(
    lane: Option<&'a GitBranchSync>,
    mirrors: Option<&'a MirrorConfigCheck>,
) -> Option<&'a [vulcan_sync::GitMirrorConfigIssue]> {
    match (lane, mirrors) {
        (Some(lane), Some(_)) => Some(&lane.mirror_config),
        (_, Some(check)) => Some(&check.issues),
        (Some(lane), None) if !lane.mirror_config.is_empty() => Some(&lane.mirror_config),
        _ => None,
    }
}

/// Whether one finished job shows that `cause` has gone. A job that gives
/// no evidence (a failure before the branch lane ran) resolves nothing but
/// what success resolves.
fn resolves(
    cause: &Cause,
    job: &SyncJob,
    lane: Option<&GitBranchSync>,
    mirrors: Option<&MirrorConfigCheck>,
) -> bool {
    if job.state == SyncJobState::Succeeded && cause.resolved_by_success() {
        return true;
    }
    match cause {
        // Only a lane that did its work (or found nothing to pull) ends a
        // pause or a deferral: a failed lane says nothing, and a paused one
        // does not fix a deferral, nor a deferred one a pause.
        Cause::BranchPaused | Cause::BranchDeferred => lane.is_some_and(|lane| {
            matches!(
                lane.action,
                GitBranchSyncAction::UpToDate
                    | GitBranchSyncAction::FastForwarded
                    | GitBranchSyncAction::Merged
                    | GitBranchSyncAction::Rebased
                    | GitBranchSyncAction::Adopted
                    | GitBranchSyncAction::Skipped
            )
        }),
        Cause::MirrorConfig(name) => mirror_config_issues(lane, mirrors)
            .is_some_and(|issues| !issues.iter().any(|issue| issue.remote.as_str() == name)),
        Cause::Mirror(name) => {
            // A mirror found not set up is that problem now, not this one.
            mirror_config_issues(lane, mirrors)
                .is_some_and(|issues| issues.iter().any(|issue| issue.remote.as_str() == name))
                || lane.is_some_and(|lane| {
                    lane.mirrors
                        .iter()
                        .any(|mirror| mirror.remote.as_str() == name && mirror.is_current())
                })
                || mirrors.is_some_and(|check| {
                    !check
                        .configured
                        .iter()
                        .any(|remote| remote.as_str() == name)
                })
        }
        _ => false,
    }
}

/// One open problem, as `vulcan sync status` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenProblem {
    pub wiki_id: String,
    pub cause: String,
    pub class: ProblemClass,
    pub opened_unix_ms: u64,
    /// Whether a notice about it went out (or it was seeded at startup as
    /// already notified).
    pub notified: bool,
    /// The few words of the notice title.
    pub what: String,
    /// The notice's last line: the one thing to do.
    pub fix: String,
}

/// The open problems the daemon keeps under `state_root`, for the wikis
/// `wikis` names (every wiki when it is `None`). Empty without a
/// `problems.json`; read directly, so it works without the daemon.
pub fn open_problems(
    state_root: &Path,
    wikis: Option<&BTreeSet<String>>,
    now_ms: u64,
) -> std::io::Result<Vec<OpenProblem>> {
    let path = state_root.join("daemon").join(PROBLEMS_FILE);
    let Some(ProblemsFile { problems, .. }) = read_problems(&path)? else {
        return Ok(Vec::new());
    };
    let words = ProblemTracker::in_memory(NoticePolicy::default(), "this device");
    Ok(problems
        .iter()
        .filter(|problem| wikis.is_none_or(|wikis| wikis.contains(&problem.wiki_id)))
        .map(|problem| {
            let notice = words.notice(problem, NoticeKind::Opened, now_ms);
            let title = notice.alert.desktop_title();
            let body = notice.alert.desktop_body();
            OpenProblem {
                wiki_id: problem.wiki_id.clone(),
                cause: problem.cause.clone(),
                class: problem.class,
                opened_unix_ms: problem.opened_unix_ms,
                notified: problem.notified.is_some(),
                what: title
                    .split_once(": ")
                    .map_or(title.as_str(), |(_, what)| what)
                    .to_string(),
                fix: body.lines().last().unwrap_or_default().to_string(),
            }
        })
        .collect())
}

/// The open problems the daemon keeps under `state_root`, as stored; empty
/// without a `problems.json`.
pub fn stored_problems(state_root: &Path) -> std::io::Result<Vec<Problem>> {
    Ok(
        read_problems(&state_root.join("daemon").join(PROBLEMS_FILE))?
            .map_or_else(Vec::new, |file| file.problems),
    )
}

/// The problem key of the notice that told of `problem`: the part of its
/// `notified` id before the last `:`.
#[must_use]
pub fn notified_key(problem: &Problem) -> Option<String> {
    problem
        .notified
        .as_deref()
        .and_then(|notice| notice.rsplit_once(':'))
        .map(|(key, _)| key.to_string())
}

fn read_problems(path: &Path) -> std::io::Result<Option<ProblemsFile>> {
    let Some(bytes) = vulcan_core::durable::read_bounded(path, MAX_PROBLEMS_BYTES)? else {
        return Ok(None);
    };
    let file: ProblemsFile = serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
    if file.version != PROBLEMS_VERSION
        || file.problems.len() > MAX_PROBLEMS
        || file.fixed.len() > MAX_PROBLEMS
    {
        return Err(std::io::Error::other(
            "unsupported problems file version or count",
        ));
    }
    let mut seen = BTreeSet::new();
    for problem in &file.problems {
        if Cause::parse(&problem.cause).is_none()
            || ulid::Ulid::from_string(&problem.id).is_err()
            || !seen.insert((problem.wiki_id.clone(), problem.cause.clone()))
        {
            return Err(std::io::Error::other(
                "the problems file has an unknown cause, a bad id, or a duplicate",
            ));
        }
    }
    if file.fixed.iter().any(|problem| {
        Cause::parse(&problem.cause).is_none() || ulid::Ulid::from_string(&problem.id).is_err()
    }) {
        return Err(std::io::Error::other(
            "the problems file has a fixed problem with an unknown cause or a bad id",
        ));
    }
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use vulcan_sync::{
        GitMirrorConfigIssue, GitMirrorConfigProblem, GitMirrorPush, GitRefName, GitRemote,
        SyncError, SyncJobTrigger, SyncState, SyncStatus, SyncStatusPause, SYNC_CONTRACT_VERSION,
    };

    const MIN: u64 = MINUTE_MS;

    fn job(wiki: &str, id: &str, state: SyncJobState, error: Option<SyncError>) -> SyncJob {
        SyncJob {
            version: SYNC_CONTRACT_VERSION,
            id: id.to_string(),
            wiki_id: Some(wiki.to_string()),
            backend: "git".to_string(),
            vault: PathBuf::from("/vault"),
            trigger: SyncJobTrigger::Poll,
            state,
            status: None,
            error,
        }
    }

    fn succeeded(id: &str) -> SyncJob {
        job("alpha", id, SyncJobState::Succeeded, None)
    }

    fn failed(id: &str, category: SyncErrorCategory, retryable: bool) -> SyncJob {
        job(
            "alpha",
            id,
            SyncJobState::Failed,
            Some(SyncError::new(category, "it went wrong", retryable)),
        )
    }

    fn busy(id: &str) -> SyncJob {
        job(
            "alpha",
            id,
            SyncJobState::Failed,
            Some(
                SyncError::new(SyncErrorCategory::Busy, "the working tree changed", true)
                    .with_kind(SyncErrorKind::WorktreeChanged),
            ),
        )
    }

    fn paused(id: &str, reason: GitSyncPauseReason, branch: Option<GitBranchPause>) -> SyncJob {
        let mut paused = job("alpha", id, SyncJobState::Paused, None);
        paused.status = Some(SyncStatus {
            state: SyncState::Paused,
            backend: "git".to_string(),
            vault: PathBuf::from("/vault"),
            local_revision: None,
            remote_revision: None,
            accepted_revision: None,
            unresolved_conflicts: 0,
            detail: Some("paused for a reason".to_string()),
            pause: Some(SyncStatusPause {
                reason,
                branch_pause: branch,
                detail: None,
            }),
        });
        paused
    }

    fn lane(action: GitBranchSyncAction) -> GitBranchSync {
        GitBranchSync {
            branch: GitRefName::parse("refs/heads/main").expect("branch"),
            remote: None,
            upstream: None,
            tracking: None,
            before: None,
            after: None,
            action,
            pause: None,
            detail: None,
            pushed: false,
            push_detail: None,
            push_outcome: None,
            mirrors: Vec::new(),
            mirror_config: Vec::new(),
        }
    }

    fn mirror(name: &str, outcome: GitMirrorOutcome) -> GitMirrorPush {
        GitMirrorPush {
            remote: GitRemote::parse(name).expect("remote"),
            outcome,
            commit: None,
            detail: Some("failed to push".to_string()),
            device_backup: None,
            tags: None,
        }
    }

    fn mirror_check(configured: &[&str], missing: &[&str]) -> MirrorConfigCheck {
        MirrorConfigCheck {
            configured: configured
                .iter()
                .map(|name| GitRemote::parse(*name).expect("remote"))
                .collect(),
            issues: missing
                .iter()
                .map(|name| GitMirrorConfigIssue {
                    remote: GitRemote::parse(*name).expect("remote"),
                    problem: GitMirrorConfigProblem::MissingRemote,
                })
                .collect(),
        }
    }

    fn causes(job: &SyncJob, lane: Option<&GitBranchSync>) -> Vec<(String, ProblemClass)> {
        failing_causes(job, lane, None)
            .into_iter()
            .map(|failing| (failing.cause.key(), failing.class))
            .collect()
    }

    fn fresh() -> ProblemTracker {
        ProblemTracker::in_memory(NoticePolicy::default(), "enterprise")
    }

    #[test]
    fn every_outcome_classifies_by_its_typed_fields() {
        use ProblemClass::{NeedsYou, Persisting};
        let one = |cause: &str, class| vec![(cause.to_string(), class)];
        for pause in [
            GitBranchPause::SharedCommits,
            GitBranchPause::MergeCommits,
            GitBranchPause::InteractiveRebase,
            GitBranchPause::FastForwardOnly,
            GitBranchPause::UnrelatedHistory,
            GitBranchPause::OtherBranch,
            GitBranchPause::RebaseConflict,
            GitBranchPause::MergeConflict,
        ] {
            assert_eq!(
                causes(
                    &paused("j", GitSyncPauseReason::BranchPaused, Some(pause)),
                    None
                ),
                one("branch-paused", NeedsYou)
            );
        }
        assert_eq!(
            causes(&paused("j", GitSyncPauseReason::HeadMoved, None), None),
            one("head-moved", Persisting)
        );
        assert_eq!(
            causes(
                &paused("j", GitSyncPauseReason::OperationInProgress, None),
                None
            ),
            one("git-operation", Persisting)
        );
        let mut raced = lane(GitBranchSyncAction::Rebased);
        raced.push_outcome = Some(GitBranchPushOutcome::RemoteAdvanced);
        raced.push_detail = Some("anything at all".to_string());
        assert_eq!(
            causes(
                &failed("j", SyncErrorCategory::Repository, true),
                Some(&raced)
            ),
            one("push-race", Persisting)
        );
        assert_eq!(causes(&busy("j"), None), one("capture-busy", Persisting));
        assert_eq!(
            causes(&failed("j", SyncErrorCategory::Network, true), None),
            one("network", Persisting)
        );
        assert_eq!(
            causes(&failed("j", SyncErrorCategory::Repository, true), None),
            one("failure:repository", Persisting)
        );
        assert_eq!(
            causes(&failed("j", SyncErrorCategory::Busy, true), None),
            one("failure:busy", Persisting),
            "a held lock is busy, not a changing tree"
        );
        assert_eq!(
            causes(&failed("j", SyncErrorCategory::Authentication, false), None),
            one("failure:authentication", NeedsYou)
        );
        assert_eq!(
            causes(&job("alpha", "j", SyncJobState::Conflicted, None), None),
            one("conflict", NeedsYou)
        );
        assert_eq!(
            causes(&succeeded("j"), Some(&lane(GitBranchSyncAction::Deferred))),
            one("branch-deferred", NeedsYou)
        );
        let mut mirrored = lane(GitBranchSyncAction::UpToDate);
        mirrored.mirrors = vec![
            mirror("backup", GitMirrorOutcome::Failed),
            mirror("forge", GitMirrorOutcome::Rejected),
            mirror("fine", GitMirrorOutcome::Pushed),
            mirror("crucible", GitMirrorOutcome::Failed),
        ];
        let check = mirror_check(&["backup", "forge", "fine", "crucible"], &["crucible"]);
        mirrored.mirror_config.clone_from(&check.issues);
        let found = failing_causes(&succeeded("j"), Some(&mirrored), Some(&check))
            .into_iter()
            .map(|failing| (failing.cause.key(), failing.class))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                ("mirror-config:crucible".to_string(), NeedsYou),
                ("mirror:backup".to_string(), Persisting),
                ("mirror:forge".to_string(), Persisting),
            ]
        );
        // Paused by request or the background policy: nothing.
        let mut held = job("alpha", "j", SyncJobState::Paused, None);
        held.status = paused("j", GitSyncPauseReason::HeadMoved, None).status;
        let status = held.status.as_mut().expect("status");
        status.pause = None;
        status.detail = Some("automatic sync is paused".to_string());
        let mut tracker = fresh();
        assert!(tracker.observe_job(&held, None, false, None, 0).is_empty());
        assert!(tracker.problems().is_empty());
    }

    #[test]
    fn a_notified_problem_is_reminded_daily_from_its_last_notice() {
        const DAY: u64 = REMINDER_INTERVAL_MS;
        let mut tracker = fresh();
        let opened = tracker.observe_job(
            &failed("1", SyncErrorCategory::Authentication, false),
            None,
            false,
            None,
            MIN,
        );
        tracker.commit(&opened[0], MIN);
        assert!(tracker.due(MIN + DAY - 1).is_empty());
        let first = tracker.due(MIN + DAY);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, NoticeKind::Reminder(1));
        assert!(first[0].id().ends_with(":reminder-1"));
        assert_eq!(first[0].alert.event, crate::alerts::SYNC_REMINDER);
        assert_eq!(first[0].alert.notice.reminder, Some(1));
        assert_eq!(first[0].alert.notice.duration_seconds, Some(DAY / 1000));
        assert_eq!(
            tracker.due(MIN + DAY + 5 * MIN).len(),
            1,
            "an unrecorded reminder is offered again"
        );
        tracker.commit(&first[0], MIN + DAY + 5 * MIN);
        assert!(
            tracker.due(MIN + 2 * DAY).is_empty(),
            "counted from the last one"
        );
        let second = tracker.due(MIN + 2 * DAY + 5 * MIN);
        assert_eq!(second[0].kind, NoticeKind::Reminder(2));

        // Paused by request: kept, not reminded.
        tracker.set_paused(BTreeSet::from(["alpha".to_string()]));
        assert!(tracker.due(MIN + 10 * DAY).is_empty());
        assert_eq!(tracker.problems().len(), 1);
    }

    #[test]
    fn reminders_survive_a_restart_on_their_own_clock_or_can_be_turned_off() {
        const DAY: u64 = REMINDER_INTERVAL_MS;
        let temporary = tempfile::tempdir().expect("temporary directory");
        let mut first =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        let opened = first.observe_job(
            &failed("1", SyncErrorCategory::Authentication, false),
            None,
            false,
            None,
            0,
        );
        first.commit(&opened[0], 0);
        drop(first);
        let mut restarted = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "m",
            &[],
            None,
            DAY / 2,
        );
        assert!(
            restarted.due(DAY - 1).is_empty(),
            "not shifted to the restart"
        );
        assert_eq!(restarted.due(DAY).len(), 1);

        let off = NoticePolicy {
            reminders: false,
            ..NoticePolicy::default()
        };
        let mut quiet = ProblemTracker::load(temporary.path(), off, "m", &[], None, 0);
        assert!(quiet.due(10 * DAY).is_empty());
    }

    #[test]
    fn a_seeded_problem_is_reminded_a_day_after_seeding() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let retained = [SupervisedSyncJob {
            job: failed("old", SyncErrorCategory::Repository, false),
            triggers: vec![SyncJobTrigger::Poll],
            watch: None,
        }];
        let mut tracker = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "m",
            &retained,
            None,
            1_000,
        );
        assert!(tracker.due(1_000 + REMINDER_INTERVAL_MS - 1).is_empty());
        assert_eq!(tracker.due(1_000 + REMINDER_INTERVAL_MS).len(), 1);
    }

    #[test]
    fn transient_minutes_sets_how_long_a_persisting_problem_waits() {
        let config = DaemonNotificationConfig {
            transient_minutes: 30,
            reminders: false,
            ..DaemonNotificationConfig::default()
        };
        let policy = NoticePolicy::from_config(&config);
        assert_eq!(policy.transient_ms, 30 * MIN);
        assert!(!policy.reminders);
        assert_eq!(NoticePolicy::default().transient_ms, 15 * MIN);
        let mut tracker = ProblemTracker::in_memory(policy, "m");
        for minute in [0, 10, 20] {
            assert!(tracker
                .observe_job(&busy(&minute.to_string()), None, false, None, minute * MIN)
                .is_empty());
        }
        assert_eq!(
            tracker
                .observe_job(&busy("30"), None, false, None, 30 * MIN)
                .len(),
            1
        );
    }

    #[test]
    fn sync_status_reads_open_problems_with_their_fix_line() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let mut tracker =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        let missing = mirror_check(&["crucible"], &["crucible"]);
        tracker.observe_job(&succeeded("0"), None, false, Some(&missing), 0);
        let opened = tracker.observe_job(&succeeded("1"), None, false, Some(&missing), 0);
        tracker.commit(&opened[0], 0);
        tracker.observe_job(&busy("2"), None, false, Some(&missing), MIN);
        let all = open_problems(temporary.path(), None, 2 * MIN).expect("problems");
        assert_eq!(all.len(), 2);
        let mirror = all
            .iter()
            .find(|problem| problem.cause == "mirror-config:crucible")
            .expect("mirror problem");
        assert!(mirror.notified);
        assert_eq!(mirror.class, ProblemClass::NeedsYou);
        assert_eq!(mirror.what, "mirror `crucible` is not set up");
        assert!(
            mirror.fix.starts_with("Fix: add the remote"),
            "{}",
            mirror.fix
        );
        let busy = all
            .iter()
            .find(|problem| problem.cause == "capture-busy")
            .expect("busy problem");
        assert!(!busy.notified);
        let others = BTreeSet::from(["beta".to_string()]);
        assert!(open_problems(temporary.path(), Some(&others), 0)
            .expect("problems")
            .is_empty());
        assert!(open_problems(&temporary.path().join("none"), None, 0)
            .expect("no file")
            .is_empty());
    }

    #[test]
    fn cause_keys_round_trip() {
        for cause in [
            Cause::BranchPaused,
            Cause::HeadMoved,
            Cause::GitOperation,
            Cause::PushRace,
            Cause::CaptureBusy,
            Cause::Network,
            Cause::Failure(SyncErrorCategory::Invariant),
            Cause::Conflict,
            Cause::Paused,
            Cause::BranchDeferred,
            Cause::SharedIdentity,
            Cause::MirrorConfig("crucible".to_string()),
            Cause::Mirror("backup".to_string()),
        ] {
            assert_eq!(Cause::parse(&cause.key()), Some(cause));
        }
        assert_eq!(Cause::parse("failure:nonsense"), None);
        assert_eq!(Cause::parse("mirror:-oops"), None);
    }

    #[test]
    fn what_heals_itself_reaches_nobody() {
        let mut tracker = fresh();
        let head = paused("one", GitSyncPauseReason::HeadMoved, None);
        assert!(tracker.observe_job(&head, None, false, None, 0).is_empty());
        assert!(tracker
            .observe_job(&succeeded("two"), None, false, None, MIN)
            .is_empty());
        let mut raced = lane(GitBranchSyncAction::Rebased);
        raced.push_outcome = Some(GitBranchPushOutcome::RemoteAdvanced);
        let race = failed("three", SyncErrorCategory::Repository, true);
        assert!(tracker
            .observe_job(&race, Some(&raced), false, None, 2 * MIN)
            .is_empty());
        assert!(tracker
            .observe_job(&succeeded("four"), None, false, None, 3 * MIN)
            .is_empty());
        // Five minutes of `pictures` alternating busy and repository
        // failures, every minute, then success.
        for minute in 0..5 {
            let job = if minute % 2 == 0 {
                busy(&format!("busy-{minute}"))
            } else {
                failed(
                    &format!("repo-{minute}"),
                    SyncErrorCategory::Repository,
                    true,
                )
            };
            assert!(tracker
                .observe_job(&job, None, false, None, (10 + minute) * MIN)
                .is_empty());
        }
        assert!(tracker
            .observe_job(&succeeded("five"), None, false, None, 16 * MIN)
            .is_empty());
        assert!(tracker.problems().is_empty());
        assert!(tracker.due(60 * MIN).is_empty());
    }

    #[test]
    fn a_problem_persisting_past_its_threshold_notifies_once_and_then_fixed() {
        let mut tracker = fresh();
        assert!(tracker
            .observe_job(&busy("1"), None, false, None, 0)
            .is_empty());
        assert!(tracker
            .observe_job(&busy("2"), None, false, None, 10 * MIN)
            .is_empty());
        let opened = tracker.observe_job(&busy("3"), None, false, None, 20 * MIN);
        assert_eq!(opened.len(), 1);
        let opening = &opened[0];
        assert_eq!(opening.kind, NoticeKind::Opened);
        assert!(opening.id().ends_with(":opened"));
        assert_eq!(opening.alert.notice.cause.as_deref(), Some("capture-busy"));
        assert_eq!(opening.alert.notice.class, Some(ProblemClass::Persisting));
        assert_eq!(opening.alert.notice.failing_cycles, Some(3));
        assert_eq!(opening.alert.notice.machine.as_deref(), Some("enterprise"));
        assert_eq!(opening.alert.severity, AlertSeverity::Warning);
        tracker.commit(opening, 20 * MIN);
        assert!(tracker
            .observe_job(&busy("4"), None, false, None, 25 * MIN)
            .is_empty());
        let fixed = tracker.observe_job(&succeeded("5"), None, false, None, 30 * MIN);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].kind, NoticeKind::Fixed);
        assert_eq!(fixed[0].alert.event, SYNC_RECOVERED);
        assert_eq!(fixed[0].alert.severity, AlertSeverity::Info);
        assert_eq!(fixed[0].alert.notice.duration_seconds, Some(30 * 60));
        assert_eq!(
            fixed[0].members[0].opening.as_deref(),
            Some(opening.id()),
            "fixed goes where the opening went"
        );
        assert!(tracker.problems().is_empty());
    }

    #[test]
    fn a_long_problem_of_one_cycle_waits_for_a_second() {
        let mut tracker = fresh();
        assert!(tracker
            .observe_job(&busy("1"), None, false, None, 0)
            .is_empty());
        assert!(tracker.due(20 * MIN).is_empty(), "no tick evidence");
        assert_eq!(
            tracker
                .observe_job(&busy("2"), None, false, None, 21 * MIN)
                .len(),
            1
        );
    }

    #[test]
    fn needing_someone_notifies_at_once_and_an_upgrade_too() {
        let mut tracker = fresh();
        let branch = paused(
            "1",
            GitSyncPauseReason::BranchPaused,
            Some(GitBranchPause::SharedCommits),
        );
        let opened = tracker.observe_job(&branch, None, false, None, 0);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].alert.severity, AlertSeverity::Error);
        assert_eq!(
            opened[0].alert.branch_pause,
            Some(GitBranchPause::SharedCommits)
        );
        // A retryable failure that turns non-retryable notifies at once.
        let mut other = fresh();
        assert!(other
            .observe_job(
                &failed("1", SyncErrorCategory::Repository, true),
                None,
                false,
                None,
                0
            )
            .is_empty());
        let upgraded = other.observe_job(
            &failed("2", SyncErrorCategory::Repository, false),
            None,
            false,
            None,
            MIN,
        );
        assert_eq!(upgraded.len(), 1);
        assert_eq!(upgraded[0].alert.notice.class, Some(ProblemClass::NeedsYou));
    }

    #[test]
    fn a_mirror_whose_tags_or_backup_fail_stays_behind_until_they_arrive() {
        let mut tracker = fresh();
        let mut refused = mirror("backup", GitMirrorOutcome::UpToDate);
        refused.tags = Some(vulcan_sync::GitMirrorTags {
            outcome: GitMirrorOutcome::Rejected,
            pushed: Vec::new(),
            refused: vec!["v3".to_string()],
            detail: Some("`backup` holds `v3` at other objects".to_string()),
        });
        let mut behind = lane(GitBranchSyncAction::UpToDate);
        behind.mirrors = vec![refused];
        let configured = mirror_check(&["backup"], &[]);
        let mut notices = Vec::new();
        for minute in [0, 30] {
            for notice in tracker.observe_job(
                &succeeded(&format!("m{minute}")),
                Some(&behind),
                false,
                Some(&configured),
                minute * MIN,
            ) {
                tracker.commit(&notice, minute * MIN);
                notices.push(notice);
            }
        }
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(
            notices[0].alert.notice.mirror_outcome,
            Some(GitMirrorOutcome::Rejected)
        );

        // The branch alone being current does not fix it; the backup
        // failing keeps it open; everything current does.
        let mut backup_failing = mirror("backup", GitMirrorOutcome::UpToDate);
        backup_failing.device_backup = Some(vulcan_sync::GitMirrorRefPush {
            reference: vulcan_sync::GitRefName::parse("refs/heads/__vulcan-sync/devices/p/d")
                .expect("ref"),
            outcome: GitMirrorOutcome::Failed,
            commit: None,
            detail: Some("unreachable".to_string()),
        });
        let mut still = lane(GitBranchSyncAction::UpToDate);
        still.mirrors = vec![backup_failing];
        assert!(tracker
            .observe_job(
                &succeeded("s"),
                Some(&still),
                false,
                Some(&configured),
                31 * MIN
            )
            .is_empty());
        let mut current = lane(GitBranchSyncAction::UpToDate);
        let mut whole = mirror("backup", GitMirrorOutcome::UpToDate);
        whole.tags = Some(vulcan_sync::GitMirrorTags {
            outcome: GitMirrorOutcome::Pushed,
            pushed: vec!["v3".to_string()],
            refused: Vec::new(),
            detail: None,
        });
        current.mirrors = vec![whole];
        let fixed = tracker.observe_job(
            &succeeded("c"),
            Some(&current),
            false,
            Some(&configured),
            32 * MIN,
        );
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].kind, NoticeKind::Fixed);
    }

    #[test]
    fn a_mirror_problem_outlives_succeeding_jobs_until_the_mirror_is_current_or_removed() {
        let mut tracker = fresh();
        let mut behind = lane(GitBranchSyncAction::UpToDate);
        behind.mirrors = vec![mirror("backup", GitMirrorOutcome::Failed)];
        let configured = mirror_check(&["backup"], &[]);
        let mut notices = Vec::new();
        for minute in [0, 10, 20, 30, 40] {
            for notice in tracker.observe_job(
                &succeeded(&format!("m{minute}")),
                Some(&behind),
                false,
                Some(&configured),
                minute * MIN,
            ) {
                tracker.commit(&notice, minute * MIN);
                notices.push((minute, notice));
            }
        }
        assert_eq!(notices.len(), 1, "one notice: {notices:?}");
        assert_eq!(notices[0].0, 30, "after 30 minutes");
        // A paused or failed cycle without mirror outcomes changes nothing.
        assert!(tracker
            .observe_job(&busy("b"), None, false, Some(&configured), 41 * MIN)
            .is_empty());
        assert!(tracker
            .problems()
            .iter()
            .any(|problem| problem.cause == "mirror:backup"));
        // Removed from sync.mirrors: fixed.
        let fixed = tracker.observe_job(
            &succeeded("gone"),
            Some(&lane(GitBranchSyncAction::UpToDate)),
            false,
            Some(&mirror_check(&[], &[])),
            50 * MIN,
        );
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].kind, NoticeKind::Fixed);

        // A mirror that is current again is fixed too.
        let mut tracker = fresh();
        for minute in [0, 30] {
            for notice in tracker.observe_job(
                &succeeded("m"),
                Some(&behind),
                false,
                Some(&configured),
                minute * MIN,
            ) {
                tracker.commit(&notice, minute * MIN);
            }
        }
        let mut current = lane(GitBranchSyncAction::UpToDate);
        current.mirrors = vec![mirror("backup", GitMirrorOutcome::UpToDate)];
        let fixed = tracker.observe_job(
            &succeeded("c"),
            Some(&current),
            false,
            Some(&configured),
            31 * MIN,
        );
        assert_eq!(fixed.len(), 1);
    }

    #[test]
    fn a_mirror_that_is_not_set_up_needs_you_and_stays_until_configured() {
        let mut tracker = fresh();
        let missing = mirror_check(&["crucible"], &["crucible"]);
        assert!(
            tracker
                .observe_job(&busy("0"), None, false, Some(&missing), 0)
                .is_empty(),
            "one cycle may have read the configuration mid-edit"
        );
        let opened = tracker.observe_job(&busy("1"), None, false, Some(&missing), 0);
        assert_eq!(opened.len(), 1, "checked even when the cycle failed");
        assert_eq!(
            opened[0].alert.notice.cause.as_deref(),
            Some("mirror-config:crucible")
        );
        assert_eq!(opened[0].alert.severity, AlertSeverity::Warning);
        tracker.commit(&opened[0], 0);
        assert!(tracker
            .observe_job(&succeeded("2"), None, false, Some(&missing), MIN)
            .is_empty());
        let fixed = tracker.observe_job(
            &succeeded("3"),
            None,
            false,
            Some(&mirror_check(&["crucible"], &[])),
            2 * MIN,
        );
        assert_eq!(fixed.len(), 1);
    }

    #[test]
    fn the_branch_lane_judges_mirrors_against_the_real_upstream() {
        // The daemon's own check, against the configured remote, calls
        // `crucible` the primary; the lane knows the branch pushes to
        // `origin`, so `crucible` is a fine mirror.
        let mut tracker = fresh();
        let mut check = mirror_check(&["crucible"], &[]);
        check.issues.push(GitMirrorConfigIssue {
            remote: GitRemote::parse("crucible").expect("remote"),
            problem: GitMirrorConfigProblem::PrimaryRemote,
        });
        for (index, minute) in [0_u64, 10, 20].into_iter().enumerate() {
            let notices = tracker.observe_job(
                &succeeded(&index.to_string()),
                Some(&lane(GitBranchSyncAction::UpToDate)),
                false,
                Some(&check),
                minute * MIN,
            );
            assert!(notices.is_empty(), "{notices:?}");
        }
        assert!(tracker.problems().is_empty());
        // Without a lane (the cycle failed before it), the daemon's check
        // is all there is.
        tracker.observe_job(&busy("a"), None, false, Some(&check), 30 * MIN);
        assert!(tracker
            .problems()
            .iter()
            .any(|problem| problem.cause == "mirror-config:crucible"));
    }

    #[test]
    fn problems_and_their_notices_survive_a_restart() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let registered = BTreeSet::from(["alpha".to_string()]);
        let mut first = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "enterprise",
            &[],
            Some(&registered),
            0,
        );
        let branch = paused(
            "1",
            GitSyncPauseReason::BranchPaused,
            Some(GitBranchPause::FastForwardOnly),
        );
        let opened = first.observe_job(&branch, None, false, None, 0);
        first.commit(&opened[0], 0);
        drop(first);

        let mut restarted = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "enterprise",
            &[],
            Some(&registered),
            5 * MIN,
        );
        assert_eq!(
            restarted.problems()[0].notified.as_deref(),
            Some(opened[0].id())
        );
        assert!(
            restarted
                .observe_job(
                    &paused("2", GitSyncPauseReason::BranchPaused, None),
                    None,
                    false,
                    None,
                    6 * MIN
                )
                .is_empty(),
            "a still-paused branch does not notify again"
        );
        let fixed = restarted.observe_job(
            &succeeded("3"),
            Some(&lane(GitBranchSyncAction::FastForwarded)),
            false,
            None,
            7 * MIN,
        );
        assert_eq!(fixed.len(), 1);

        // A wiki no longer registered loses its problems silently.
        let mut tracker = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "enterprise",
            &[],
            Some(&registered),
            0,
        );
        tracker.observe_job(&busy("x"), None, false, None, 0);
        tracker.prune(&BTreeSet::new());
        assert!(tracker.problems().is_empty());
    }

    #[test]
    fn retained_attention_jobs_seed_problems_that_count_as_notified() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let retained = [
            SupervisedSyncJob {
                job: failed("old", SyncErrorCategory::Repository, false),
                triggers: vec![SyncJobTrigger::Poll],
                watch: None,
            },
            SupervisedSyncJob {
                job: paused("new", GitSyncPauseReason::BranchPaused, None),
                triggers: vec![SyncJobTrigger::Poll],
                watch: None,
            },
        ];
        let mut tracker = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "enterprise",
            &retained,
            None,
            1_000,
        );
        let problems = tracker.problems();
        assert_eq!(problems.len(), 1, "only the newest job of the wiki");
        assert_eq!(problems[0].cause, "branch-paused");
        assert!(problems[0]
            .notified
            .as_deref()
            .is_some_and(|id| id.ends_with(SEEDED_SUFFIX)));
        assert!(tracker
            .observe_job(
                &paused("again", GitSyncPauseReason::BranchPaused, None),
                None,
                false,
                None,
                2_000
            )
            .is_empty());
        assert!(tracker.unrecorded_openings(2_000, |_| false).is_empty());
        assert!(temporary
            .path()
            .join("daemon")
            .join(PROBLEMS_FILE)
            .is_file());
    }

    #[test]
    fn an_opening_the_ledger_lost_is_enqueued_again_only_while_recent() {
        let mut tracker = fresh();
        let opened = tracker.observe_job(
            &failed("1", SyncErrorCategory::Configuration, false),
            None,
            false,
            None,
            0,
        );
        tracker.commit(&opened[0], 0);
        let again = tracker.unrecorded_openings(5 * MIN, |_| false);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id(), opened[0].id());
        assert!(tracker.unrecorded_openings(5 * MIN, |_| true).is_empty());
        assert!(tracker.unrecorded_openings(11 * MIN, |_| false).is_empty());
        assert_eq!(
            tracker.protected_ids(),
            BTreeSet::from([opened[0].id().to_string()])
        );
    }

    #[test]
    fn three_foreign_bridges_open_a_shared_identity_that_expires_a_day_later() {
        // Reminders off, so only the expiry speaks.
        let mut tracker = ProblemTracker::in_memory(
            NoticePolicy {
                reminders: false,
                ..NoticePolicy::default()
            },
            "m",
        );
        assert!(tracker
            .observe_job(&succeeded("1"), None, true, None, 0)
            .is_empty());
        assert!(tracker
            .observe_job(&succeeded("2"), None, true, None, MIN)
            .is_empty());
        let opened = tracker.observe_job(&succeeded("3"), None, true, None, 2 * MIN);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].alert.event, "sync_device_identity_shared");
        tracker.commit(&opened[0], 2 * MIN);
        assert!(tracker
            .observe_job(&succeeded("4"), None, true, None, 3 * MIN)
            .is_empty());
        assert!(tracker
            .due(3 * MIN + SHARED_IDENTITY_EXPIRY_MS - 1)
            .is_empty());
        let fixed = tracker.due(3 * MIN + SHARED_IDENTITY_EXPIRY_MS);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].kind, NoticeKind::Fixed);
    }

    fn network(wiki: &str, id: &str) -> SyncJob {
        job(
            wiki,
            id,
            SyncJobState::Failed,
            Some(SyncError::new(SyncErrorCategory::Network, "offline", true)),
        )
    }

    #[test]
    fn a_short_network_blip_reaches_nobody() {
        let mut tracker = fresh();
        for wiki in ["comics", "games", "grimoire"] {
            assert!(tracker
                .observe_job(&network(wiki, "1"), None, false, None, 0)
                .is_empty());
        }
        for wiki in ["comics", "games", "grimoire"] {
            let ok = job(wiki, "2", SyncJobState::Succeeded, None);
            assert!(tracker.observe_job(&ok, None, false, None, MIN).is_empty());
        }
        assert!(tracker.due(60 * MIN).is_empty());
    }

    #[test]
    fn one_outage_of_several_wikis_is_one_notice_and_one_fixed() {
        let mut tracker = fresh();
        for (offset, wiki) in ["games", "comics", "grimoire"].iter().enumerate() {
            tracker.observe_job(&network(wiki, "1"), None, false, None, offset as u64 * 1000);
        }
        let crossed = 15 * MIN + 2_000;
        assert!(tracker.due(crossed).is_empty(), "held for the group window");
        let opened = tracker.due(crossed + NETWORK_GROUP_WINDOW_MS);
        assert_eq!(opened.len(), 1, "{opened:?}");
        let notice = &opened[0];
        assert_eq!(notice.alert.wikis, ["comics", "games", "grimoire"]);
        assert_eq!(notice.members.len(), 3);
        let comics = tracker
            .problems()
            .iter()
            .find(|problem| problem.wiki_id == "comics")
            .expect("comics")
            .id
            .clone();
        assert_eq!(
            notice.id(),
            format!("{comics}:opened"),
            "the first member's id"
        );
        tracker.commit(notice, crossed + NETWORK_GROUP_WINDOW_MS);
        assert!(tracker
            .problems()
            .iter()
            .all(|problem| problem.notified.as_deref() == Some(notice.id())));

        let back = 40 * MIN;
        for (offset, wiki) in ["grimoire", "comics", "games"].iter().enumerate() {
            let ok = job(wiki, "3", SyncJobState::Succeeded, None);
            assert!(tracker
                .observe_job(&ok, None, false, None, back + offset as u64)
                .is_empty());
        }
        let fixed = tracker.due(back + NETWORK_GROUP_WINDOW_MS);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].alert.event, SYNC_RECOVERED);
        assert_eq!(fixed[0].alert.wikis.len(), 3);
    }

    #[test]
    fn the_network_keys_keep_their_meaning() {
        let count = NoticePolicy {
            network_mode: NetworkNotificationMode::Count,
            network_failure_count: 3,
            ..NoticePolicy::default()
        };
        let mut tracker = ProblemTracker::in_memory(count, "m");
        for id in ["1", "2"] {
            tracker.observe_job(&network("alpha", id), None, false, None, 0);
        }
        assert!(tracker.due(NETWORK_GROUP_WINDOW_MS).is_empty());
        tracker.observe_job(&network("alpha", "3"), None, false, None, 0);
        assert_eq!(tracker.due(NETWORK_GROUP_WINDOW_MS).len(), 1);

        let ignore = NoticePolicy {
            network_mode: NetworkNotificationMode::Ignore,
            ..NoticePolicy::default()
        };
        let mut tracker = ProblemTracker::in_memory(ignore, "m");
        for minute in 0..100 {
            tracker.observe_job(&network("alpha", "x"), None, false, None, minute * MIN);
        }
        assert!(tracker.due(200 * MIN).is_empty());

        let immediate = NoticePolicy {
            network_mode: NetworkNotificationMode::Immediate,
            ..NoticePolicy::default()
        };
        let mut tracker = ProblemTracker::in_memory(immediate, "m");
        tracker.observe_job(&network("alpha", "1"), None, false, None, 0);
        assert_eq!(tracker.due(NETWORK_GROUP_WINDOW_MS).len(), 1);
    }

    #[test]
    fn a_network_failure_fixed_inside_the_group_window_is_withdrawn() {
        let immediate = NoticePolicy {
            network_mode: NetworkNotificationMode::Immediate,
            ..NoticePolicy::default()
        };
        let mut tracker = ProblemTracker::in_memory(immediate, "m");
        tracker.observe_job(&network("alpha", "1"), None, false, None, 0);
        tracker.observe_job(&succeeded("2"), None, false, None, 5_000);
        assert!(tracker.due(10 * MIN).is_empty());
    }

    fn network_group(tracker: &mut ProblemTracker) -> PendingNotice {
        tracker.observe_job(&network("alpha", "1"), None, false, None, 0);
        tracker.observe_job(&network("beta", "2"), None, false, None, 0);
        let group = tracker.due(NETWORK_GROUP_WINDOW_MS + 1);
        assert_eq!(group.len(), 1);
        assert_eq!(group[0].members.len(), 2);
        assert!(group[0].alert.notice.closes.is_none(), "only fixes close");
        tracker.commit(&group[0], NETWORK_GROUP_WINDOW_MS + 1);
        group.into_iter().next().expect("group")
    }

    fn immediate_tracker() -> ProblemTracker {
        ProblemTracker::in_memory(
            NoticePolicy {
                network_mode: NetworkNotificationMode::Immediate,
                ..NoticePolicy::default()
            },
            "m",
        )
    }

    /// Fixes of the wikis named, in one job each at `at`, released from the
    /// batch.
    fn fix(tracker: &mut ProblemTracker, wikis: &[&str], at: u64) -> Vec<PendingNotice> {
        let mut fixes = Vec::new();
        for (index, wiki) in wikis.iter().enumerate() {
            fixes.extend(tracker.observe_job(
                &job(
                    wiki,
                    &format!("fix-{at}-{index}"),
                    SyncJobState::Succeeded,
                    None,
                ),
                None,
                false,
                None,
                at,
            ));
        }
        // Network fixes wait in the group batch too.
        fixes.extend(tracker.due(at + NETWORK_GROUP_WINDOW_MS + 1));
        for notice in &fixes {
            tracker.commit(notice, at + NETWORK_GROUP_WINDOW_MS + 1);
        }
        fixes
    }

    fn key(notice_id: &str) -> String {
        notice_id.rsplit_once(':').expect("notice id").0.to_string()
    }

    fn members(group: &PendingNotice) -> (String, String) {
        let id = |wiki: &str| {
            group
                .members
                .iter()
                .find(|member| member.wiki_id == wiki)
                .expect("member")
                .problem_id
                .clone()
        };
        (id("alpha"), id("beta"))
    }

    #[test]
    fn a_groups_key_closes_with_its_last_member_whichever_goes_first() {
        // The group's key is its first member's (alpha's) own id.
        for first in ["alpha", "beta"] {
            let mut tracker = immediate_tracker();
            let group = network_group(&mut tracker);
            let (alpha, beta) = members(&group);
            assert_eq!(key(group.id()), alpha);
            let second = if first == "alpha" { "beta" } else { "alpha" };
            let early = fix(&mut tracker, &[first], MIN);
            assert_eq!(early.len(), 1);
            assert_eq!(early[0].kind, NoticeKind::Fixed);
            let closes = early[0].alert.notice.closes.clone().expect("closes");
            if first == "alpha" {
                assert!(
                    closes.is_empty(),
                    "beta still holds the group's key: {closes:?}"
                );
            } else {
                assert_eq!(closes, std::slice::from_ref(&beta), "only beta's own key");
            }
            let late = fix(&mut tracker, &[second], 10 * MIN);
            let mut closes = late[0].alert.notice.closes.clone().expect("closes");
            closes.sort();
            let mut expected = vec![alpha.clone()];
            if first == "alpha" {
                expected.push(beta.clone());
                expected.sort();
            }
            assert_eq!(closes, expected, "the last member closes the group");
        }
    }

    #[test]
    fn both_members_fixed_at_once_close_everything() {
        let mut tracker = immediate_tracker();
        let group = network_group(&mut tracker);
        let (alpha, beta) = members(&group);
        let fixes = fix(&mut tracker, &["alpha", "beta"], MIN);
        assert_eq!(fixes.len(), 1, "combined in the batch");
        let mut closes = fixes[0].alert.notice.closes.clone().expect("closes");
        closes.sort();
        let mut expected = vec![alpha, beta];
        expected.sort();
        assert_eq!(closes, expected);
    }

    #[test]
    fn one_job_can_fix_one_problem_and_open_another() {
        let mut tracker = fresh();
        let opened = tracker.observe_job(
            &paused("1", GitSyncPauseReason::BranchPaused, None),
            None,
            false,
            None,
            0,
        );
        tracker.commit(&opened[0], 0);
        // The branch is unstuck, but the push now fails for good.
        let both = tracker.observe_job(
            &failed("2", SyncErrorCategory::Authentication, false),
            Some(&lane(GitBranchSyncAction::Rebased)),
            false,
            None,
            MIN,
        );
        let kinds = both.iter().map(|notice| notice.kind).collect::<Vec<_>>();
        assert_eq!(kinds, [NoticeKind::Fixed, NoticeKind::Opened]);
        assert_ne!(both[0].id(), both[1].id());
        assert_eq!(both[0].alert.job_id, both[1].alert.job_id);
    }

    #[test]
    fn only_a_lane_that_did_its_work_ends_a_branch_pause_or_deferral() {
        let open = |tracker: &mut ProblemTracker, action| {
            let notices = tracker.observe_job(&succeeded("1"), Some(&lane(action)), false, None, 0);
            for notice in &notices {
                tracker.commit(notice, 0);
            }
            assert!(tracker
                .problems()
                .iter()
                .any(|problem| problem.cause == "branch-paused"
                    || problem.cause == "branch-deferred"));
        };
        let causes = |tracker: &ProblemTracker| {
            tracker
                .problems()
                .iter()
                .map(|problem| problem.cause.clone())
                .collect::<Vec<_>>()
        };

        let mut tracker = fresh();
        open(&mut tracker, GitBranchSyncAction::Paused);
        let failed_lane = tracker.observe_job(
            &failed("2", SyncErrorCategory::Repository, true),
            Some(&lane(GitBranchSyncAction::Failed)),
            false,
            None,
            MIN,
        );
        assert!(failed_lane.is_empty(), "{failed_lane:?}");
        let deferred = tracker.observe_job(
            &succeeded("3"),
            Some(&lane(GitBranchSyncAction::Deferred)),
            false,
            None,
            2 * MIN,
        );
        assert!(
            deferred
                .iter()
                .all(|notice| notice.kind != NoticeKind::Fixed),
            "a deferred lane does not fix a pause: {deferred:?}"
        );
        assert!(causes(&tracker).contains(&"branch-paused".to_string()));
        let fixed = tracker.observe_job(
            &succeeded("4"),
            Some(&lane(GitBranchSyncAction::Rebased)),
            false,
            None,
            3 * MIN,
        );
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].kind, NoticeKind::Fixed);
        assert!(causes(&tracker).is_empty(), "{:?}", causes(&tracker));

        let mut deferral = fresh();
        open(&mut deferral, GitBranchSyncAction::Deferred);
        deferral.observe_job(
            &succeeded("2"),
            Some(&lane(GitBranchSyncAction::Paused)),
            false,
            None,
            MIN,
        );
        assert!(causes(&deferral).contains(&"branch-deferred".to_string()));
        deferral.observe_job(
            &succeeded("3"),
            Some(&lane(GitBranchSyncAction::Skipped)),
            false,
            None,
            2 * MIN,
        );
        assert!(causes(&deferral).is_empty(), "{:?}", causes(&deferral));
    }

    #[test]
    fn a_network_blip_before_cycles_that_end_paused_reaches_nobody() {
        let mut tracker = fresh();
        assert!(tracker
            .observe_job(&network("alpha", "1"), None, false, None, 0)
            .is_empty());
        for (index, minute) in [5_u64, 15, 25, 35].into_iter().enumerate() {
            let notices = tracker.observe_job(
                &paused(
                    &format!("p{index}"),
                    GitSyncPauseReason::OperationInProgress,
                    None,
                ),
                None,
                false,
                None,
                minute * MIN,
            );
            assert!(
                notices
                    .iter()
                    .all(|notice| notice.alert.notice.cause.as_deref() != Some("network")),
                "{notices:?}"
            );
        }
        let due = tracker.due(40 * MIN);
        assert!(
            due.iter()
                .all(|notice| notice.alert.notice.cause.as_deref() != Some("network")),
            "a cycle that reached the remote ends the network streak: {due:?}"
        );
        assert!(tracker
            .problems()
            .iter()
            .all(|problem| problem.cause != "network"));
    }

    #[test]
    fn a_network_outage_between_two_busy_cycles_breaks_the_busy_streak() {
        let mut tracker = fresh();
        assert!(tracker
            .observe_job(&busy("1"), None, false, None, 0)
            .is_empty());
        tracker.observe_job(&network("alpha", "2"), None, false, None, 5 * MIN);
        tracker.observe_job(&network("alpha", "3"), None, false, None, 10 * MIN);
        let notices = tracker.observe_job(&busy("4"), None, false, None, 21 * MIN);
        assert!(notices.is_empty(), "{notices:?}");
        let busy_problem = tracker
            .problems()
            .iter()
            .find(|problem| problem.cause == "capture-busy")
            .expect("a new busy streak");
        assert_eq!(busy_problem.failing_cycles, 1);
        assert_eq!(busy_problem.opened_unix_ms, 21 * MIN);
    }

    #[test]
    fn busy_and_repository_failures_in_turn_still_surface() {
        let mut tracker = fresh();
        let mut opened = Vec::new();
        for step in 0_u64..8 {
            let job = if step % 2 == 0 {
                busy(&format!("b{step}"))
            } else {
                failed(&format!("r{step}"), SyncErrorCategory::Repository, true)
            };
            opened.extend(tracker.observe_job(&job, None, false, None, step * 5 * MIN));
        }
        let causes = opened
            .iter()
            .filter_map(|notice| notice.alert.notice.cause.clone())
            .collect::<BTreeSet<_>>();
        assert!(causes.contains("capture-busy"), "{causes:?}");
        assert!(causes.contains("failure:repository"), "{causes:?}");
    }

    #[test]
    fn a_seeded_persisting_problem_opens_unnotified_and_can_still_notify() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let retained = [
            SupervisedSyncJob {
                job: failed("old", SyncErrorCategory::Repository, true),
                triggers: vec![SyncJobTrigger::Poll],
                watch: None,
            },
            SupervisedSyncJob {
                job: job(
                    "beta",
                    "stuck",
                    SyncJobState::Failed,
                    Some(SyncError::new(
                        SyncErrorCategory::Authentication,
                        "denied",
                        false,
                    )),
                ),
                triggers: vec![SyncJobTrigger::Poll],
                watch: None,
            },
        ];
        let mut tracker = ProblemTracker::load(
            temporary.path(),
            NoticePolicy::default(),
            "m",
            &retained,
            None,
            10 * MIN,
        );
        let persisting = tracker
            .problems()
            .iter()
            .find(|problem| problem.wiki_id == "alpha")
            .expect("seeded");
        assert_eq!(persisting.notified, None);
        assert_eq!(persisting.opened_unix_ms, 10 * MIN);
        let needs_you = tracker
            .problems()
            .iter()
            .find(|problem| problem.wiki_id == "beta")
            .expect("seeded");
        assert!(needs_you.seeded());
        let notices = tracker.observe_job(
            &failed("again", SyncErrorCategory::Repository, true),
            None,
            false,
            None,
            30 * MIN,
        );
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].kind, NoticeKind::Opened);
    }

    #[test]
    fn a_fixed_notice_not_yet_recorded_survives_a_restart() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let mut first =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        let opened = first.observe_job(
            &failed("1", SyncErrorCategory::Authentication, false),
            None,
            false,
            None,
            0,
        );
        first.commit(&opened[0], 0);
        let fixed = first.observe_job(&succeeded("2"), None, false, None, MIN);
        assert_eq!(fixed.len(), 1);
        // The daemon stops before the ledger takes the fixed notice.
        drop(first);
        let mut second =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        assert!(second.problems().is_empty());
        let again = second.due(MIN + FIXED_RETRY_MS);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id(), fixed[0].id());
        second.commit(&again[0], MIN + FIXED_RETRY_MS);
        let third =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        assert!(third.protected_ids().is_empty());
    }

    #[test]
    fn the_wikis_one_outage_notice_opened_are_reminded_in_one() {
        let mut tracker = fresh();
        for (offset, wiki) in ["games", "comics"].iter().enumerate() {
            tracker.observe_job(&network(wiki, "1"), None, false, None, offset as u64 * 1000);
        }
        assert!(tracker.due(15 * MIN + 2_000).is_empty());
        let opened = tracker.due(15 * MIN + 2_000 + NETWORK_GROUP_WINDOW_MS);
        assert_eq!(opened.len(), 1);
        tracker.commit(&opened[0], 20 * MIN);
        let reminders = tracker.due(20 * MIN + REMINDER_INTERVAL_MS);
        assert_eq!(reminders.len(), 1, "{reminders:?}");
        assert_eq!(reminders[0].members.len(), 2);
        assert_eq!(reminders[0].alert.wikis, ["comics", "games"]);
        tracker.commit(&reminders[0], 20 * MIN + REMINDER_INTERVAL_MS);
        assert!(tracker
            .problems()
            .iter()
            .all(|problem| problem.reminders == 1));
    }

    #[test]
    fn a_mirror_with_commits_of_its_own_says_so() {
        let mut tracker = fresh();
        let mut refused = lane(GitBranchSyncAction::UpToDate);
        refused.mirrors = vec![mirror("backup", GitMirrorOutcome::Rejected)];
        let check = mirror_check(&["backup"], &[]);
        tracker.observe_job(&succeeded("1"), Some(&refused), false, Some(&check), 0);
        let opened = tracker.observe_job(
            &succeeded("2"),
            Some(&refused),
            false,
            Some(&check),
            duration_ms(MIRROR_BEHIND_ALERT),
        );
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(
            opened[0].alert.notice.mirror_outcome,
            Some(GitMirrorOutcome::Rejected)
        );
        assert!(
            opened[0]
                .alert
                .desktop_title()
                .ends_with("has commits or tags of its own"),
            "{}",
            opened[0].alert.desktop_title()
        );
        assert_eq!(
            tracker.problems()[0].mirror_outcome,
            Some(GitMirrorOutcome::Rejected)
        );
    }

    #[test]
    fn ignored_network_problems_are_not_reminded() {
        let immediate = NoticePolicy {
            network_mode: NetworkNotificationMode::Immediate,
            ..NoticePolicy::default()
        };
        let mut tracker = ProblemTracker::in_memory(immediate, "m");
        tracker.observe_job(&network("alpha", "1"), None, false, None, 0);
        let opened = tracker.due(NETWORK_GROUP_WINDOW_MS);
        tracker.commit(&opened[0], NETWORK_GROUP_WINDOW_MS);
        tracker.policy.network_mode = NetworkNotificationMode::Ignore;
        assert!(tracker
            .due(NETWORK_GROUP_WINDOW_MS + REMINDER_INTERVAL_MS)
            .is_empty());
    }

    #[test]
    fn a_falling_behind_mirror_found_not_set_up_becomes_that_problem() {
        let mut tracker = fresh();
        let mut behind = lane(GitBranchSyncAction::UpToDate);
        behind.mirrors = vec![mirror("crucible", GitMirrorOutcome::Failed)];
        let fine = mirror_check(&["crucible"], &[]);
        tracker.observe_job(&succeeded("1"), Some(&behind), false, Some(&fine), 0);
        let opened = tracker.observe_job(
            &succeeded("2"),
            Some(&behind),
            false,
            Some(&fine),
            duration_ms(MIRROR_BEHIND_ALERT),
        );
        assert_eq!(opened.len(), 1);
        tracker.commit(&opened[0], duration_ms(MIRROR_BEHIND_ALERT));
        let missing = mirror_check(&["crucible"], &["crucible"]);
        let fixed = tracker.observe_job(
            &busy("3"),
            None,
            false,
            Some(&missing),
            duration_ms(MIRROR_BEHIND_ALERT) + MIN,
        );
        assert_eq!(fixed.len(), 1, "{fixed:?}");
        assert_eq!(fixed[0].kind, NoticeKind::Fixed);
        assert_eq!(
            fixed[0].alert.notice.cause.as_deref(),
            Some("mirror:crucible")
        );
        assert!(tracker
            .problems()
            .iter()
            .any(|problem| problem.cause == "mirror-config:crucible"));
    }

    #[test]
    fn an_unchanged_state_is_not_written_again() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let path = temporary.path().join("daemon").join(PROBLEMS_FILE);
        let mut tracker =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        assert!(path.is_file(), "the first load writes the file");
        std::fs::remove_file(&path).expect("remove");
        tracker.observe_job(&succeeded("1"), None, false, None, MIN);
        tracker.due(2 * MIN);
        assert!(!path.exists(), "nothing changed, nothing written");
        tracker.observe_job(&busy("2"), None, false, None, 3 * MIN);
        assert!(path.is_file());
        // A state read from the file counts as written.
        drop(tracker);
        let mut reloaded =
            ProblemTracker::load(temporary.path(), NoticePolicy::default(), "m", &[], None, 0);
        std::fs::remove_file(&path).expect("remove");
        reloaded.due(4 * MIN);
        assert!(!path.exists());
    }
}
