//! Secret-minimal daemon attention events and local delivery.

use crate::registry::{DaemonNotificationConfig, NetworkNotificationMode};
use crate::sync::DaemonSyncExecution;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use vulcan_sync::{SyncErrorCategory, SyncJob, SyncJobState};

const DESKTOP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_STREAK_JOB_IDS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertSeverity {
    /// Good news, such as a wiki syncing again after a reported failure.
    Info,
    Warning,
    Error,
}

impl AlertSeverity {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncAlert {
    pub version: u32,
    pub event: String,
    pub severity: AlertSeverity,
    pub job_id: String,
    pub wiki_id: String,
    pub state: SyncJobState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<SyncErrorCategory>,
    pub retryable: bool,
    /// Why the wiki needs attention when the state alone does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SyncAlertReason>,
    /// For `branch_paused`: what stopped the branch, which decides the fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_pause: Option<vulcan_sync::GitBranchPause>,
    /// One line of what went wrong: the error text with credentials
    /// redacted, the vault path shortened, and the length bounded. The full
    /// text is in the failure log (`vulcan sync failures`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Every wiki a combined notice covers, when one network outage failed
    /// or recovered several at once; `wiki_id` and `job_id` are the first's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wikis: Vec<String>,
    /// The problem fields of a notice (`docs/specs/git-sync/sync-notices.md`);
    /// optional and additive, so the event version stays 1.
    #[serde(flatten)]
    pub notice: SyncNoticeFields,
}

/// What a notice says about the problem behind it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncNoticeFields {
    /// `<problem id>:<opened|reminder-N|fixed>`; the ledger key and the
    /// webhook idempotency key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<crate::problems::ProblemClass>,
    /// The cause key, such as `branch-paused` or `mirror-config:crucible`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// The daemon's device name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_unix_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_cycles: Option<u32>,
    /// How long the problem lasted, on a fixed notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u64>,
    /// Which reminder this is, on a reminder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<u32>,
}

/// A secret-free reason code; delivery turns it into guidance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncAlertReason {
    /// The checked-out branch could not take the upstream's commits: it
    /// diverged under fast-forward-only pulls, or a merge or rebase
    /// conflicted and was aborted. The branch was left as it was.
    BranchPaused,
    /// Upstream commits have waited longer than [`BRANCH_DEFERRAL_ALERT`]
    /// because uncommitted edits in the checkout overlap them.
    BranchDeferred,
    /// This device's remote safety head kept receiving history another
    /// checkout wrote: two checkouts or installations share its identity.
    SharedDeviceIdentity,
    /// A mirror remote has not received the primary's branch tip for longer
    /// than [`MIRROR_BEHIND_ALERT`].
    MirrorBehind,
}

/// The event of a wiki syncing again after a reported failure.
pub const SYNC_RECOVERED: &str = "sync_recovered";

/// The event of a daily reminder that a notified problem is still open.
pub const SYNC_REMINDER: &str = "sync_reminder";

/// How long a mirror remote may keep failing or refusing the branch tip
/// before the wiki needs someone; a mirror another device just moved ahead
/// catches up within a cycle or two.
pub const MIRROR_BEHIND_ALERT: std::time::Duration = std::time::Duration::from_mins(30);

/// How many foreign bridges of a wiki's device backup, within one daemon
/// run, raise [`SyncAlertReason::SharedDeviceIdentity`]; a single one can be
/// an old checkout's last cycle.
pub const FOREIGN_BRIDGE_ALERT: u32 = 3;

/// How long the branch lane may defer to uncommitted edits before the
/// wiki needs someone.
pub const BRANCH_DEFERRAL_ALERT: std::time::Duration = std::time::Duration::from_mins(30);

impl SyncAlert {
    #[must_use]
    pub fn from_execution(execution: &DaemonSyncExecution) -> Option<Self> {
        let lane = execution
            .report
            .as_ref()
            .and_then(|report| report.sync.branch.as_ref())
            .filter(|branch| branch.action == vulcan_app::sync::GitBranchSyncAction::Paused);
        let mut alert = Self::from_job_and_branch(&execution.job.job, lane.is_some())?;
        if alert.reason == Some(SyncAlertReason::BranchPaused) {
            alert.branch_pause = lane.and_then(|lane| lane.pause);
        }
        Some(alert)
    }

    fn from_job_and_branch(job: &vulcan_sync::SyncJob, branch_paused: bool) -> Option<Self> {
        match Self::from_job(job) {
            Some(mut alert) => {
                if branch_paused {
                    alert.reason = Some(SyncAlertReason::BranchPaused);
                }
                Some(alert)
            }
            // With the worktree synchronized, the file lane can succeed
            // while the branch lane pauses; the branch still needs someone.
            None if branch_paused && job.state == SyncJobState::Succeeded => Some(Self {
                version: 1,
                event: "sync_branch_paused".to_string(),
                severity: AlertSeverity::Warning,
                job_id: job.id.clone(),
                wiki_id: job
                    .wiki_id
                    .clone()
                    .unwrap_or_else(|| "<unregistered>".to_string()),
                state: job.state,
                category: None,
                retryable: false,
                reason: Some(SyncAlertReason::BranchPaused),
                branch_pause: None,
                detail: None,
                wikis: Vec::new(),
                notice: SyncNoticeFields::default(),
            }),
            None => None,
        }
    }

    #[must_use]
    pub fn from_job(job: &vulcan_sync::SyncJob) -> Option<Self> {
        let (event, severity) = match job.state {
            SyncJobState::Failed => ("sync_failed", AlertSeverity::Error),
            SyncJobState::Conflicted => ("sync_conflicted", AlertSeverity::Warning),
            // A pause someone asked for, or a background-policy hold
            // (battery, metered network), needs nobody.
            SyncJobState::Paused if held_back(job) => return None,
            SyncJobState::Paused => ("sync_paused", AlertSeverity::Warning),
            _ => return None,
        };
        let error = job.error.as_ref();
        Some(Self {
            version: 1,
            event: event.to_string(),
            severity,
            job_id: job.id.clone(),
            wiki_id: job
                .wiki_id
                .clone()
                .unwrap_or_else(|| "<unregistered>".to_string()),
            state: job.state,
            category: error.map(|error| error.category),
            retryable: error.is_some_and(|error| error.retryable),
            reason: (job.state == SyncJobState::Paused && job_branch_paused(job))
                .then_some(SyncAlertReason::BranchPaused),
            branch_pause: job
                .status
                .as_ref()
                .and_then(|status| status.pause.as_ref())
                .and_then(|pause| pause.branch_pause),
            detail: job_detail(job),
            wikis: Vec::new(),
            notice: SyncNoticeFields::default(),
        })
    }

    /// The wikis this notice is about.
    #[must_use]
    pub fn wikis(&self) -> Vec<&str> {
        if self.wikis.is_empty() {
            vec![self.wiki_id.as_str()]
        } else {
            self.wikis.iter().map(String::as_str).collect()
        }
    }

    /// One notice for several of the same event; the detail survives when
    /// they all share it.
    pub(crate) fn combine(mut alerts: Vec<Self>) -> Self {
        alerts.sort_by(|left, right| left.wiki_id.cmp(&right.wiki_id));
        let mut wikis = alerts
            .iter()
            .flat_map(|alert| alert.wikis().into_iter().map(str::to_string))
            .collect::<Vec<_>>();
        wikis.dedup();
        let shared_detail = alerts.iter().all(|alert| alert.detail == alerts[0].detail);
        let mut combined = alerts.swap_remove(0);
        if wikis.len() > 1 {
            combined.wikis = wikis;
            if !shared_detail {
                combined.detail = None;
            }
        }
        combined
    }

    /// The notice limited to `keep`, for a reader who may not see every
    /// wiki it names; `None` when none is left.
    #[must_use]
    pub fn narrowed(&self, keep: &[&str]) -> Option<Self> {
        let wikis = self.wikis();
        if keep.len() == wikis.len() {
            return Some(self.clone());
        }
        let first = *keep.first()?;
        let mut narrowed = self.clone();
        narrowed.wiki_id = first.to_string();
        narrowed.wikis = if keep.len() > 1 {
            keep.iter().map(|wiki| (*wiki).to_string()).collect()
        } else {
            Vec::new()
        };
        Some(narrowed)
    }

    fn wiki_list(&self) -> String {
        self.wikis()
            .iter()
            .map(|wiki| format!("`{wiki}`"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The notice that `job` succeeded for a wiki whose failure was reported.
    #[must_use]
    pub fn recovered(job: &vulcan_sync::SyncJob) -> Self {
        Self {
            version: 1,
            event: SYNC_RECOVERED.to_string(),
            severity: AlertSeverity::Info,
            job_id: job.id.clone(),
            wiki_id: job
                .wiki_id
                .clone()
                .unwrap_or_else(|| "<unregistered>".to_string()),
            state: job.state,
            category: None,
            retryable: false,
            reason: None,
            branch_pause: None,
            detail: None,
            wikis: Vec::new(),
            notice: SyncNoticeFields::default(),
        }
    }

    #[must_use]
    pub fn log_line(&self) -> String {
        if self.event == SYNC_RECOVERED {
            return format!(
                "level=info event={SYNC_RECOVERED} wiki={} job={}; syncs again",
                self.wikis().join(","),
                self.job_id
            );
        }
        let category = self.category.map_or("none".to_string(), |category| {
            format!("{category:?}").to_ascii_lowercase()
        });
        let detail = self
            .detail
            .as_deref()
            .map_or(String::new(), |detail| format!("{detail}; "));
        format!(
            "level={} event={} wiki={} job={} category={} retryable={}; {detail}details: vulcan sync failures {}",
            self.severity.as_str(),
            self.event,
            self.wikis().join(","),
            self.job_id,
            category,
            self.retryable,
            self.wiki_id,
        )
    }

    fn fingerprint(&self) -> String {
        format!(
            "{}:{:?}:{:?}:{}:{:?}",
            self.event, self.state, self.category, self.retryable, self.reason
        )
    }

    pub(crate) fn desktop_title(&self) -> &'static str {
        if self.event == SYNC_RECOVERED {
            return "Vulcan sync recovered";
        }
        if self.reason == Some(SyncAlertReason::BranchPaused) {
            return "Vulcan sync: branch needs you";
        }
        if self.reason == Some(SyncAlertReason::BranchDeferred) {
            return "Vulcan sync: uncommitted edits hold the branch back";
        }
        if self.reason == Some(SyncAlertReason::SharedDeviceIdentity) {
            return "Vulcan sync: two checkouts share a device identity";
        }
        if self.reason == Some(SyncAlertReason::MirrorBehind) {
            return "Vulcan sync: a mirror remote is falling behind";
        }
        match self.state {
            SyncJobState::Failed => "Vulcan sync failed",
            SyncJobState::Conflicted => "Vulcan sync needs resolution",
            SyncJobState::Paused => "Vulcan sync paused",
            _ => "Vulcan sync needs attention",
        }
    }

    pub(crate) fn desktop_body(&self) -> String {
        if self.event == SYNC_RECOVERED {
            if !self.wikis.is_empty() {
                return format!("Wikis {} sync again.", self.wiki_list());
            }
            return format!("Wiki `{}` syncs again.", self.wiki_id);
        }
        if self.reason == Some(SyncAlertReason::BranchPaused) {
            use vulcan_sync::GitBranchPause as Pause;
            let (why, fix) = match self.branch_pause {
                Some(Pause::SharedCommits) => (
                    "its local commits are also on another branch or worktree, which a rebase would leave behind",
                    "Merge instead (`git pull --no-rebase && git push`), or rebase that branch too",
                ),
                Some(Pause::MergeCommits) => (
                    "its local commits include merges a rebase would flatten",
                    "Merge (`git pull --no-rebase && git push`)",
                ),
                Some(Pause::InteractiveRebase) => (
                    "pull.rebase=interactive asks for a person",
                    "Run `git pull` in the wiki, finish the rebase, and `git push`",
                ),
                Some(Pause::FastForwardOnly) => (
                    "it diverged and only fast-forwards are allowed",
                    "Run `git pull --rebase && git push` in the wiki",
                ),
                Some(Pause::UnrelatedHistory) => (
                    "the upstream history was rewritten (a force-pushed rewrite such as `git lfs migrate`), so the branch shares no commit with it",
                    "If the local commits are already upstream in rewritten form, keep a backup ref and run `git reset --keep @{upstream}` in the wiki; otherwise carry the local changes over by hand",
                ),
                Some(Pause::RebaseConflict | Pause::MergeConflict) => (
                    "combining the local commits with the upstream conflicted, and the attempt was undone",
                    "Run `git pull --rebase` in the wiki, resolve the conflicts, and `git push`",
                ),
                None => (
                    "local commits could not be combined with the upstream automatically",
                    "Run `git pull --rebase && git push` in the wiki (resolving any conflict)",
                ),
            };
            return format!(
                "Wiki `{wiki}`: the branch was left as it was because {why}. {fix}, then `vulcan sync refresh {wiki}`.",
                wiki = self.wiki_id
            );
        }
        if self.reason == Some(SyncAlertReason::SharedDeviceIdentity) {
            return format!(
                "Wiki `{wiki}`: this device's remote backup received history another checkout wrote {FOREIGN_BRIDGE_ALERT} times; both are kept each time. Another checkout of this vault on this device, or another installation with a copy of this device key, syncs under the same ID: remove the extra checkout, or run `vulcan device replace` on the other installation.",
                wiki = self.wiki_id
            );
        }
        if self.reason == Some(SyncAlertReason::MirrorBehind) {
            return format!(
                "Wiki `{wiki}`: a mirror remote has not received the branch for over {minutes} minutes; the primary remote is unaffected. Run `vulcan sync run {wiki}` to see each mirror's error; a mirror with commits of its own is never force-pushed.",
                wiki = self.wiki_id,
                minutes = MIRROR_BEHIND_ALERT.as_secs() / 60
            );
        }
        if self.reason == Some(SyncAlertReason::BranchDeferred) {
            return format!(
                "Wiki `{wiki}`: upstream commits have waited over {minutes} minutes because uncommitted edits in the checkout overlap them. Commit or discard those edits (`git status` in the wiki); sync then continues by itself.",
                wiki = self.wiki_id,
                minutes = BRANCH_DEFERRAL_ALERT.as_secs() / 60
            );
        }
        let what = match self.state {
            SyncJobState::Failed => "sync failed",
            SyncJobState::Conflicted => "sync needs conflict resolution",
            SyncJobState::Paused => "sync paused",
            _ => "needs attention",
        };
        let reason = self.category.map_or(String::new(), |category| {
            format!(" ({})", format!("{category:?}").to_ascii_lowercase())
        });
        let detail = self.detail.as_deref().map_or(String::new(), |detail| {
            format!(": {}", detail.trim_end_matches('.'))
        });
        let retry = if self.retryable {
            " It will be retried."
        } else {
            ""
        };
        if !self.wikis.is_empty() {
            let retry = if self.retryable {
                " They will be retried."
            } else {
                ""
            };
            return format!(
                "Wikis {} {what}{reason}{detail}.{retry} Details: `vulcan sync failures <wiki>`.",
                self.wiki_list()
            );
        }
        format!(
            "Wiki `{wiki}` {what}{reason}{detail}.{retry} Details: `vulcan sync failures {wiki}`.",
            wiki = self.wiki_id
        )
    }
}

/// Whether a paused job was held back by a pause someone asked for or the
/// background policy, which needs nobody.
pub(crate) fn held_back(job: &vulcan_sync::SyncJob) -> bool {
    job.state == SyncJobState::Paused
        && job.status.as_ref().is_some_and(|status| {
            status.pause.is_none()
                && status
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.starts_with(crate::sync::HELD_BACK_DETAIL))
        })
}

/// Whether a paused job stopped because its branch lane paused: the typed
/// pause, or in a status an older daemon retained, the Debug name it stored.
pub(crate) fn job_branch_paused(job: &vulcan_sync::SyncJob) -> bool {
    job.status
        .as_ref()
        .is_some_and(|status| match &status.pause {
            Some(pause) => pause.reason == vulcan_sync::GitSyncPauseReason::BranchPaused,
            None => status.detail.as_deref() == Some("BranchPaused"),
        })
}

/// The one-line detail of a job that needs attention: its error, or for a
/// pause the status detail saying why.
pub(crate) fn job_detail(job: &vulcan_sync::SyncJob) -> Option<String> {
    let text = job
        .error
        .as_ref()
        .map(|error| error.message.as_str())
        .or_else(|| {
            job.status
                .as_ref()
                .and_then(|status| status.detail.as_deref())
        })?;
    let summary = vulcan_app::sync_failures::summarize_error(text, Some(&job.vault));
    (!summary.is_empty()).then_some(summary)
}

/// The failure log record of a job that needs attention.
#[must_use]
pub fn failure_record(job: &vulcan_sync::SyncJob) -> vulcan_app::sync_failures::SyncFailureRecord {
    let outcome = format!("{:?}", job.state).to_ascii_lowercase();
    let message = job
        .error
        .as_ref()
        .map(|error| error.message.as_str())
        .or_else(|| {
            job.status
                .as_ref()
                .and_then(|status| status.detail.as_deref())
        })
        .unwrap_or("no error text was reported");
    vulcan_app::sync_failures::SyncFailureRecord::new(
        vulcan_app::sync_failures::SyncFailureOrigin::Daemon,
        outcome,
        &job.vault,
        message,
    )
    .with_wiki(job.wiki_id.as_deref())
    .with_job(Some(&job.id))
    .with_category(
        job.error.as_ref().map(|error| error.category),
        job.error.as_ref().is_some_and(|error| error.retryable),
    )
    .with_pause(job.status.as_ref().and_then(|status| status.pause.as_ref()))
}

#[derive(Debug, Default)]
pub struct SyncAlertTracker {
    last_by_wiki: BTreeMap<String, String>,
    /// When each wiki's branch lane started deferring, and whether that
    /// streak has been reported.
    deferred_since: BTreeMap<String, (Instant, bool)>,
    /// Foreign bridges of each wiki's device backup in this daemon run.
    foreign_bridges: BTreeMap<String, u32>,
    /// When each wiki's mirrors started falling behind, and whether that
    /// streak has been reported.
    mirror_behind_since: BTreeMap<String, (Instant, bool)>,
}

impl SyncAlertTracker {
    #[must_use]
    pub fn from_retained_jobs(jobs: &[crate::supervisor::SupervisedSyncJob]) -> Self {
        let mut tracker = Self::default();
        for retained in jobs {
            tracker.prime(&retained.job);
        }
        tracker
    }

    fn prime(&mut self, job: &vulcan_sync::SyncJob) {
        let wiki = job
            .wiki_id
            .as_deref()
            .unwrap_or("<unregistered>")
            .to_string();
        if let Some(alert) = SyncAlert::from_job(job) {
            self.last_by_wiki.insert(wiki, alert.fingerprint());
        } else {
            self.last_by_wiki.remove(&wiki);
        }
    }

    /// Returns a new or changed attention event. A healthy execution clears
    /// the per-wiki fingerprint so a later recurrence is delivered again.
    pub fn observe(&mut self, execution: &DaemonSyncExecution) -> Option<SyncAlert> {
        self.observe_at(execution, Instant::now())
    }

    fn observe_at(&mut self, execution: &DaemonSyncExecution, now: Instant) -> Option<SyncAlert> {
        let foreign = execution
            .report
            .as_ref()
            .and_then(|report| report.sync.device_backup.as_ref())
            .is_some_and(|backup| {
                backup.outcome == vulcan_sync::GitDeviceBackupOutcome::Bridged
                    && backup.foreign_history
            });
        let shared = self.foreign_bridge_alert(&execution.job.job, foreign);
        let mirror = self.mirror_alert(execution, now);
        let deferred = self.deferral_alert(execution, now).or(shared).or(mirror);
        let wiki = execution
            .job
            .job
            .wiki_id
            .as_deref()
            .unwrap_or("<unregistered>")
            .to_string();
        let Some(alert) = SyncAlert::from_execution(execution) else {
            // Only a success shows that sync works again, and is news after a
            // reported failure; a cancelled or held-back job keeps the
            // reported state, so the same trouble is not announced twice.
            if execution.job.job.state == SyncJobState::Succeeded
                && self.last_by_wiki.remove(&wiki).is_some()
            {
                return deferred.or_else(|| Some(SyncAlert::recovered(&execution.job.job)));
            }
            return deferred;
        };
        let fingerprint = alert.fingerprint();
        if self.last_by_wiki.get(&wiki) == Some(&fingerprint) {
            return None;
        }
        self.last_by_wiki.insert(wiki, fingerprint);
        Some(alert)
    }
}

impl SyncAlertTracker {
    /// Reports once when a wiki's branch lane has deferred to uncommitted
    /// edits for longer than [`BRANCH_DEFERRAL_ALERT`]; any other lane
    /// outcome ends the streak.
    fn deferral_alert(
        &mut self,
        execution: &DaemonSyncExecution,
        now: Instant,
    ) -> Option<SyncAlert> {
        let deferred = execution
            .report
            .as_ref()
            .and_then(|report| report.sync.branch.as_ref())
            .is_some_and(|branch| branch.action == vulcan_app::sync::GitBranchSyncAction::Deferred);
        self.deferral_alert_for(&execution.job.job, deferred, now)
    }

    /// Reports once when some mirror of a wiki has not been current for
    /// longer than [`MIRROR_BEHIND_ALERT`]. A cycle that brings every mirror
    /// up to date ends the streak; one that reports no mirrors (a failed or
    /// paused cycle, or none configured) leaves it as it is.
    fn mirror_alert(&mut self, execution: &DaemonSyncExecution, now: Instant) -> Option<SyncAlert> {
        let mirrors = execution
            .report
            .as_ref()
            .and_then(|report| report.sync.branch.as_ref())
            .map_or(&[][..], |branch| branch.mirrors.as_slice());
        let current =
            (!mirrors.is_empty()).then(|| mirrors.iter().all(|mirror| mirror.outcome.is_current()));
        self.mirror_alert_for(&execution.job.job, current, now)
    }

    /// `current` is `None` when the cycle reported no mirrors.
    fn mirror_alert_for(
        &mut self,
        job: &vulcan_sync::SyncJob,
        current: Option<bool>,
        now: Instant,
    ) -> Option<SyncAlert> {
        let current = current?;
        let wiki = job
            .wiki_id
            .clone()
            .unwrap_or_else(|| "<unregistered>".to_string());
        if current {
            self.mirror_behind_since.remove(&wiki);
            return None;
        }
        let (since, reported) = self
            .mirror_behind_since
            .entry(wiki.clone())
            .or_insert((now, false));
        if *reported || now.duration_since(*since) < MIRROR_BEHIND_ALERT {
            return None;
        }
        *reported = true;
        Some(SyncAlert {
            version: 1,
            event: "sync_mirror_behind".to_string(),
            severity: AlertSeverity::Warning,
            job_id: job.id.clone(),
            wiki_id: wiki,
            state: job.state,
            category: None,
            retryable: true,
            reason: Some(SyncAlertReason::MirrorBehind),
            branch_pause: None,
            detail: None,
            wikis: Vec::new(),
            notice: SyncNoticeFields::default(),
        })
    }

    /// Counts foreign bridges per wiki and reports once when they reach
    /// [`FOREIGN_BRIDGE_ALERT`].
    fn foreign_bridge_alert(
        &mut self,
        job: &vulcan_sync::SyncJob,
        foreign: bool,
    ) -> Option<SyncAlert> {
        if !foreign {
            return None;
        }
        let wiki = job
            .wiki_id
            .clone()
            .unwrap_or_else(|| "<unregistered>".to_string());
        let count = self.foreign_bridges.entry(wiki.clone()).or_default();
        *count += 1;
        (*count == FOREIGN_BRIDGE_ALERT).then(|| SyncAlert {
            version: 1,
            event: "sync_device_identity_shared".to_string(),
            severity: AlertSeverity::Warning,
            job_id: job.id.clone(),
            wiki_id: wiki,
            state: job.state,
            category: None,
            retryable: false,
            reason: Some(SyncAlertReason::SharedDeviceIdentity),
            branch_pause: None,
            detail: None,
            wikis: Vec::new(),
            notice: SyncNoticeFields::default(),
        })
    }

    fn deferral_alert_for(
        &mut self,
        job: &vulcan_sync::SyncJob,
        deferred: bool,
        now: Instant,
    ) -> Option<SyncAlert> {
        let wiki = job
            .wiki_id
            .clone()
            .unwrap_or_else(|| "<unregistered>".to_string());
        if !deferred {
            self.deferred_since.remove(&wiki);
            return None;
        }
        let (since, reported) = self
            .deferred_since
            .entry(wiki.clone())
            .or_insert((now, false));
        if *reported || now.duration_since(*since) < BRANCH_DEFERRAL_ALERT {
            return None;
        }
        *reported = true;
        Some(SyncAlert {
            version: 1,
            event: "sync_branch_deferred".to_string(),
            severity: AlertSeverity::Warning,
            job_id: job.id.clone(),
            wiki_id: wiki,
            state: job.state,
            category: None,
            retryable: true,
            reason: Some(SyncAlertReason::BranchDeferred),
            branch_pause: None,
            detail: None,
            wikis: Vec::new(),
            notice: SyncNoticeFields::default(),
        })
    }
}

#[derive(Debug)]
struct NetworkStreak {
    count: u32,
    job_ids: BTreeSet<String>,
    first_observed: Instant,
    latest: SyncAlert,
    notified: bool,
    notified_job_id: Option<String>,
}

/// How long notices of network trouble wait for others like them, so one
/// outage that breaks several wikis (a forge restarting) is one notice, and
/// so is their recovery.
pub(crate) const NETWORK_GROUP_WINDOW: Duration = Duration::from_secs(30);

/// When network failures reach the people and programs behind every sink
/// (desktop, Telegram, webhooks, commands): `network_mode` decides whether
/// one failure is news or only one that persists, a recovery is announced
/// only for a failure that was, and notices close together are combined.
/// Other failures pass at once. The journal and the failure log record every
/// attempt either way.
#[derive(Debug)]
pub(crate) struct NetworkNoticePolicy {
    config: DaemonNotificationConfig,
    streaks: BTreeMap<String, NetworkStreak>,
    /// Network notices waiting for [`NETWORK_GROUP_WINDOW`], and since when.
    batch: Vec<SyncAlert>,
    batch_since: Option<Instant>,
}

impl NetworkNoticePolicy {
    pub(crate) fn new(config: DaemonNotificationConfig) -> Self {
        Self {
            config,
            streaks: BTreeMap::new(),
            batch: Vec::new(),
            batch_since: None,
        }
    }

    pub(crate) fn prime(&mut self, jobs: &[crate::supervisor::SupervisedSyncJob]) {
        for retained in jobs {
            if matches!(
                retained.job.state,
                SyncJobState::Queued | SyncJobState::Running
            ) {
                continue;
            }
            let _ = self.observe(&retained.job, None);
        }
        // Restart state, not news.
        self.batch.clear();
        self.batch_since = None;
    }

    pub(crate) fn observe(
        &mut self,
        job: &SyncJob,
        reported: Option<&SyncAlert>,
    ) -> Option<SyncAlert> {
        self.observe_at(job, reported, Instant::now())
    }

    fn observe_at(
        &mut self,
        job: &SyncJob,
        reported: Option<&SyncAlert>,
        now: Instant,
    ) -> Option<SyncAlert> {
        let wiki = job.wiki_id.as_deref().unwrap_or("<unregistered>");
        if job.state != SyncJobState::Failed
            || job.error.as_ref().map(|error| error.category) != Some(SyncErrorCategory::Network)
        {
            let streak = self.streaks.remove(wiki);
            let recovered = reported.filter(|alert| alert.event == SYNC_RECOVERED);
            if let (Some(streak), Some(recovered)) = (streak, recovered) {
                // A failure nobody heard of needs no all-clear; one still
                // waiting in the batch is withdrawn.
                if !streak.notified {
                    return None;
                }
                let before = self.batch.len();
                self.batch.retain(|alert| alert.wiki_id != wiki);
                if self.batch.len() != before {
                    if self.batch.is_empty() {
                        self.batch_since = None;
                    }
                    return None;
                }
                self.hold(recovered.clone(), now);
                return None;
            }
            return reported.cloned();
        }
        if self.config.network_mode == NetworkNotificationMode::Immediate {
            return reported.cloned();
        }
        if self.config.network_mode == NetworkNotificationMode::Ignore {
            return None;
        }
        let alert = SyncAlert::from_job(job)?;
        let streak = self
            .streaks
            .entry(wiki.to_string())
            .or_insert_with(|| NetworkStreak {
                count: 0,
                job_ids: BTreeSet::new(),
                first_observed: now,
                latest: alert.clone(),
                notified: false,
                notified_job_id: None,
            });
        if streak.job_ids.insert(alert.job_id.clone()) {
            if streak.job_ids.len() > MAX_STREAK_JOB_IDS {
                streak.job_ids.pop_first();
            }
            streak.count = streak.count.saturating_add(1);
            streak.latest = alert;
        }
        if self.config.network_mode == NetworkNotificationMode::Count
            && !streak.notified
            && streak.count >= self.config.network_failure_count
        {
            streak.notified = true;
            streak.notified_job_id = Some(streak.latest.job_id.clone());
            let latest = streak.latest.clone();
            self.hold(latest, now);
        }
        None
    }

    fn hold(&mut self, alert: SyncAlert, now: Instant) {
        self.batch.push(alert);
        self.batch_since.get_or_insert(now);
    }

    /// Notices whose time has come: failures that crossed the duration
    /// threshold join the batch, and a batch older than
    /// [`NETWORK_GROUP_WINDOW`] goes out, one notice per event.
    pub(crate) fn due(&mut self) -> Vec<SyncAlert> {
        self.due_at(Instant::now())
    }

    pub(crate) fn due_at(&mut self, now: Instant) -> Vec<SyncAlert> {
        if self.config.network_mode == NetworkNotificationMode::Duration {
            let deadline = Duration::from_secs(u64::from(self.config.network_failure_minutes) * 60);
            let crossed = self
                .streaks
                .values_mut()
                .filter_map(|streak| {
                    if streak.notified || now.duration_since(streak.first_observed) < deadline {
                        return None;
                    }
                    streak.notified = true;
                    streak.notified_job_id = Some(streak.latest.job_id.clone());
                    Some(streak.latest.clone())
                })
                .collect::<Vec<_>>();
            for alert in crossed {
                self.hold(alert, now);
            }
        }
        let Some(since) = self.batch_since else {
            return Vec::new();
        };
        if now.duration_since(since) < NETWORK_GROUP_WINDOW {
            return Vec::new();
        }
        self.batch_since = None;
        let mut by_event: BTreeMap<String, Vec<SyncAlert>> = BTreeMap::new();
        for alert in std::mem::take(&mut self.batch) {
            by_event.entry(alert.event.clone()).or_default().push(alert);
        }
        by_event.into_values().map(SyncAlert::combine).collect()
    }

    pub(crate) fn acknowledge_existing(&mut self, alert: &SyncAlert) {
        for wiki in alert.wikis() {
            if let Some(streak) = self.streaks.get_mut(wiki) {
                if alert.wikis.is_empty() && !streak.job_ids.contains(&alert.job_id) {
                    continue;
                }
                streak.notified = true;
                streak.notified_job_id = Some(streak.latest.job_id.clone());
            }
        }
    }

    /// Lets a notice that could not be recorded be sent again later.
    pub(crate) fn rearm(&mut self, alert: &SyncAlert) {
        if alert.event == SYNC_RECOVERED {
            return;
        }
        for wiki in alert.wikis() {
            if let Some(streak) = self.streaks.get_mut(wiki) {
                streak.notified = false;
                streak.notified_job_id = None;
            }
        }
    }

    /// Whether the retained state of a wiki at daemon start is still news.
    pub(crate) fn reconcile(&self, alert: &SyncAlert) -> bool {
        if alert.category != Some(SyncErrorCategory::Network) {
            return true;
        }
        match self.config.network_mode {
            NetworkNotificationMode::Immediate => true,
            NetworkNotificationMode::Ignore | NetworkNotificationMode::Duration => false,
            NetworkNotificationMode::Count => {
                self.streaks.get(&alert.wiki_id).is_some_and(|streak| {
                    streak.notified_job_id.as_deref() == Some(alert.job_id.as_str())
                })
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Every target constructs only its native variant; tests exercise all command
// renderers on one host so release behavior does not drift unnoticed.
#[allow(dead_code)]
enum DesktopPlatform {
    Android,
    Linux,
    MacOs,
    Windows,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopCommand {
    program: &'static str,
    args: Vec<String>,
}

fn desktop_command(platform: DesktopPlatform, alert: &SyncAlert) -> DesktopCommand {
    let title = alert.desktop_title().to_string();
    let body = alert.desktop_body();
    match platform {
        DesktopPlatform::Android => DesktopCommand {
            program: "termux-notification",
            args: vec![
                "--title".to_string(),
                title,
                "--content".to_string(),
                body,
                "--group".to_string(),
                "vulcan-sync".to_string(),
                "--priority".to_string(),
                if alert.severity == AlertSeverity::Error {
                    "high"
                } else {
                    "default"
                }
                .to_string(),
            ],
        },
        DesktopPlatform::Linux => DesktopCommand {
            program: "notify-send",
            args: vec![
                "--app-name=Vulcan".to_string(),
                format!(
                    "--urgency={}",
                    if alert.severity == AlertSeverity::Error {
                        "critical"
                    } else {
                        "normal"
                    }
                ),
                title,
                body,
            ],
        },
        DesktopPlatform::MacOs => DesktopCommand {
            program: "osascript",
            args: vec![
                "-e".to_string(),
                "on run argv".to_string(),
                "-e".to_string(),
                "display notification (item 2 of argv) with title (item 1 of argv)".to_string(),
                "-e".to_string(),
                "end run".to_string(),
                title,
                body,
            ],
        },
        DesktopPlatform::Windows => DesktopCommand {
            program: "powershell.exe",
            args: vec![
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.NotifyIcon]::new() | ForEach-Object { $_.Icon = [System.Drawing.SystemIcons]::Warning; $_.BalloonTipTitle = $args[0]; $_.BalloonTipText = $args[1]; $_.Visible = $true; $_.ShowBalloonTip(5000); Start-Sleep -Milliseconds 5500; $_.Dispose() }".to_string(),
                title,
                body,
            ],
        },
    }
}

/// Delivers one native notification without invoking a shell. Absence of the
/// platform helper is reported to the operational log by the caller and never
/// changes synchronization state.
pub fn deliver_desktop(alert: &SyncAlert) -> io::Result<()> {
    #[cfg(target_os = "android")]
    let platform = DesktopPlatform::Android;
    #[cfg(target_os = "linux")]
    let platform = DesktopPlatform::Linux;
    #[cfg(target_os = "macos")]
    let platform = DesktopPlatform::MacOs;
    #[cfg(target_os = "windows")]
    let platform = DesktopPlatform::Windows;
    #[cfg(not(any(
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    )))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "desktop notifications are unsupported on this platform",
    ));

    #[cfg(any(
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    ))]
    {
        let plan = desktop_command(platform, alert);
        let mut child = Command::new(plan.program)
            .args(plan.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "desktop notification helper exited with {status}"
                    )))
                };
            }
            if started.elapsed() >= DESKTOP_TIMEOUT {
                child.kill()?;
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "desktop notification helper timed out",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::SupervisedSyncJob;
    use crate::sync::DaemonSyncExecution;
    use std::path::PathBuf;
    use vulcan_sync::{SyncError, SyncJob, SyncJobState, SyncJobTrigger, SYNC_CONTRACT_VERSION};

    fn execution(state: SyncJobState, error: Option<SyncError>) -> DaemonSyncExecution {
        DaemonSyncExecution {
            job: SupervisedSyncJob {
                job: SyncJob {
                    version: SYNC_CONTRACT_VERSION,
                    id: "job-1".to_string(),
                    wiki_id: Some("alpha".to_string()),
                    backend: "git".to_string(),
                    vault: PathBuf::from("/vault"),
                    trigger: SyncJobTrigger::Poll,
                    state,
                    status: None,
                    error,
                },
                triggers: vec![SyncJobTrigger::Poll],
                watch: None,
            },
            report: None,
        }
    }

    #[test]
    fn failure_alerts_carry_a_redacted_one_line_detail() {
        let failed = execution(
            SyncJobState::Failed,
            Some(SyncError::new(
                SyncErrorCategory::Configuration,
                "cannot synchronize with malformed configuration at /vault/.vulcan/config.toml: \
                 TOML parse error at line 3, column 1\n  |\n3 | shared = true\n  | ^^^^^^\nunknown field `shared`",
                false,
            )),
        );
        let alert = SyncAlert::from_execution(&failed).expect("alert");
        let detail = "cannot synchronize with malformed configuration at .vulcan/config.toml: TOML parse error at line 3, column 1 unknown field `shared`";
        assert_eq!(alert.detail.as_deref(), Some(detail));
        assert_eq!(
            alert.desktop_body(),
            format!("Wiki `alpha` sync failed (configuration): {detail}. Details: `vulcan sync failures alpha`.")
        );
        assert!(alert.log_line().contains(detail));
        assert!(alert
            .log_line()
            .ends_with("details: vulcan sync failures alpha"));
        let json = serde_json::to_value(&alert).expect("json");
        assert_eq!(json["detail"], detail);

        let record = failure_record(&failed.job.job);
        assert_eq!(record.wiki_id.as_deref(), Some("alpha"));
        assert_eq!(record.job_id.as_deref(), Some("job-1"));
        assert_eq!(record.outcome, "failed");
        assert_eq!(record.category, Some(SyncErrorCategory::Configuration));
        assert!(record.message.contains("unknown field `shared`"));
    }

    #[test]
    fn attention_states_are_structured_and_secret_minimal() {
        let failed = execution(
            SyncJobState::Failed,
            Some(SyncError::new(
                SyncErrorCategory::Authentication,
                "credential https://secret@example.test leaked",
                false,
            )),
        );
        let alert = SyncAlert::from_execution(&failed).expect("alert");
        assert_eq!(alert.severity, AlertSeverity::Error);
        assert_eq!(alert.category, Some(SyncErrorCategory::Authentication));
        assert!(!alert.log_line().contains("secret"));
        assert!(!alert.desktop_body().contains("secret"));

        for state in [SyncJobState::Conflicted, SyncJobState::Paused] {
            assert_eq!(
                SyncAlert::from_execution(&execution(state, None))
                    .expect("warning")
                    .severity,
                AlertSeverity::Warning
            );
        }
        assert!(SyncAlert::from_execution(&execution(SyncJobState::Succeeded, None)).is_none());
    }

    #[test]
    fn a_paused_branch_alerts_with_guidance_even_when_the_files_synced() {
        let succeeded = execution(SyncJobState::Succeeded, None).job.job;
        assert!(SyncAlert::from_job_and_branch(&succeeded, false).is_none());
        let alert = SyncAlert::from_job_and_branch(&succeeded, true).expect("branch alert");
        assert_eq!(alert.event, "sync_branch_paused");
        assert_eq!(alert.severity, AlertSeverity::Warning);
        assert_eq!(alert.reason, Some(SyncAlertReason::BranchPaused));
        assert!(alert
            .desktop_body()
            .contains("git pull --rebase && git push"));
        assert!(alert.desktop_body().contains("vulcan sync refresh alpha"));

        // Committed-history-only cycles pause the job; the status says why.
        let mut paused = execution(SyncJobState::Paused, None).job.job;
        paused.status = Some(vulcan_sync::SyncStatus {
            state: vulcan_sync::SyncState::Paused,
            backend: "git".to_string(),
            vault: PathBuf::from("/vault"),
            local_revision: None,
            remote_revision: None,
            accepted_revision: None,
            unresolved_conflicts: 0,
            detail: Some("branch lane paused: branch diverged".to_string()),
            pause: Some(vulcan_sync::SyncStatusPause {
                reason: vulcan_sync::GitSyncPauseReason::BranchPaused,
                branch_pause: None,
                detail: Some("branch diverged".to_string()),
            }),
        });
        let alert = SyncAlert::from_job(&paused).expect("paused alert");
        assert_eq!(alert.event, "sync_paused");
        assert_eq!(alert.reason, Some(SyncAlertReason::BranchPaused));
        assert_eq!(
            serde_json::to_value(&alert).unwrap()["reason"],
            serde_json::json!("branch_paused")
        );
    }

    #[test]
    fn a_still_paused_branch_does_not_alert_again_after_a_restart() {
        let mut paused = execution(SyncJobState::Paused, None);
        paused.job.job.status = Some(vulcan_sync::SyncStatus {
            state: vulcan_sync::SyncState::Paused,
            backend: "git".to_string(),
            vault: PathBuf::from("/vault"),
            local_revision: None,
            remote_revision: None,
            accepted_revision: None,
            unresolved_conflicts: 0,
            detail: Some("branch lane paused: diverged under pull.ff=only".to_string()),
            pause: Some(vulcan_sync::SyncStatusPause {
                reason: vulcan_sync::GitSyncPauseReason::BranchPaused,
                branch_pause: Some(vulcan_sync::GitBranchPause::FastForwardOnly),
                detail: Some("diverged under pull.ff=only".to_string()),
            }),
        });
        let alert = SyncAlert::from_job(&paused.job.job).expect("paused alert");
        assert_eq!(alert.reason, Some(SyncAlertReason::BranchPaused));
        assert_eq!(
            alert.branch_pause,
            Some(vulcan_sync::GitBranchPause::FastForwardOnly)
        );
        let mut restarted = SyncAlertTracker::from_retained_jobs(std::slice::from_ref(&paused.job));
        assert!(restarted.observe(&paused).is_none());

        // A status an older daemon retained named the reason by its Debug name.
        let mut legacy = paused.job.job.clone();
        let status = legacy.status.as_mut().expect("status");
        status.pause = None;
        status.detail = Some("BranchPaused".to_string());
        assert!(job_branch_paused(&legacy));
    }

    #[test]
    fn branch_pause_guidance_follows_what_stopped_the_branch() {
        let succeeded = execution(SyncJobState::Succeeded, None).job.job;
        let mut alert = SyncAlert::from_job_and_branch(&succeeded, true).expect("branch alert");
        alert.branch_pause = Some(vulcan_sync::GitBranchPause::SharedCommits);
        let shared = alert.desktop_body();
        assert!(shared.contains("git pull --no-rebase"), "{shared}");
        assert!(!shared.contains("--rebase &&"), "{shared}");
        alert.branch_pause = Some(vulcan_sync::GitBranchPause::RebaseConflict);
        assert!(alert.desktop_body().contains("resolve the conflicts"));
        assert_eq!(
            serde_json::to_value(&alert).unwrap()["branch_pause"],
            serde_json::json!("rebase_conflict")
        );
    }

    #[test]
    fn repeated_foreign_bridges_alert_once() {
        let job = execution(SyncJobState::Succeeded, None).job.job;
        let mut tracker = SyncAlertTracker::default();
        assert!(tracker.foreign_bridge_alert(&job, false).is_none());
        for _ in 1..FOREIGN_BRIDGE_ALERT {
            assert!(tracker.foreign_bridge_alert(&job, true).is_none());
        }
        let alert = tracker
            .foreign_bridge_alert(&job, true)
            .expect("shared identity alert");
        assert_eq!(alert.reason, Some(SyncAlertReason::SharedDeviceIdentity));
        assert!(alert.desktop_body().contains("vulcan device replace"));
        assert!(tracker.foreign_bridge_alert(&job, true).is_none());
    }

    #[test]
    fn jobs_held_back_by_a_pause_or_the_background_policy_raise_no_alert() {
        for detail in [
            "automatic sync is paused",
            "automatic sync deferred by this device's background policy: metered network",
        ] {
            let mut job = execution(SyncJobState::Paused, None).job.job;
            job.status = Some(vulcan_sync::SyncStatus {
                pause: None,
                state: vulcan_sync::SyncState::Paused,
                backend: "git".to_string(),
                vault: PathBuf::from("/vault"),
                local_revision: None,
                remote_revision: None,
                accepted_revision: None,
                unresolved_conflicts: 0,
                detail: Some(detail.to_string()),
            });
            assert!(SyncAlert::from_job(&job).is_none(), "{detail}");
        }
    }

    #[test]
    fn a_branch_deferred_for_half_an_hour_alerts_once_per_streak() {
        let job = execution(SyncJobState::Succeeded, None).job.job;
        let mut tracker = SyncAlertTracker::default();
        let start = Instant::now();
        assert!(tracker.deferral_alert_for(&job, true, start).is_none());
        let late = start + BRANCH_DEFERRAL_ALERT;
        let alert = tracker
            .deferral_alert_for(&job, true, late)
            .expect("deferral alert");
        assert_eq!(alert.event, "sync_branch_deferred");
        assert_eq!(alert.reason, Some(SyncAlertReason::BranchDeferred));
        assert!(alert.desktop_body().contains("uncommitted edits"));
        assert!(tracker
            .deferral_alert_for(&job, true, late + BRANCH_DEFERRAL_ALERT)
            .is_none());
        // Any other outcome ends the streak; a new one waits again.
        assert!(tracker.deferral_alert_for(&job, false, late).is_none());
        assert!(tracker.deferral_alert_for(&job, true, late).is_none());
        assert!(tracker
            .deferral_alert_for(&job, true, late + BRANCH_DEFERRAL_ALERT)
            .is_some());
    }

    #[test]
    fn a_mirror_behind_for_half_an_hour_alerts_once_per_streak() {
        let job = execution(SyncJobState::Succeeded, None).job.job;
        let mut tracker = SyncAlertTracker::default();
        let start = Instant::now();
        let late = start + MIRROR_BEHIND_ALERT;
        assert!(tracker.mirror_alert_for(&job, Some(false), start).is_none());
        // A cycle that reports no mirrors neither alerts nor ends the streak.
        assert!(tracker.mirror_alert_for(&job, None, late).is_none());
        let alert = tracker
            .mirror_alert_for(&job, Some(false), late)
            .expect("mirror alert");
        assert_eq!(alert.event, "sync_mirror_behind");
        assert_eq!(alert.reason, Some(SyncAlertReason::MirrorBehind));
        assert!(alert.desktop_body().contains("never force-pushed"));
        assert!(tracker
            .mirror_alert_for(&job, Some(false), late + MIRROR_BEHIND_ALERT)
            .is_none());
        // Every mirror current ends the streak; a new one waits again.
        assert!(tracker.mirror_alert_for(&job, Some(true), late).is_none());
        assert!(tracker.mirror_alert_for(&job, Some(false), late).is_none());
        assert!(tracker
            .mirror_alert_for(&job, Some(false), late + MIRROR_BEHIND_ALERT)
            .is_some());
    }

    #[test]
    fn tracker_deduplicates_state_but_resets_after_recovery() {
        let failed = execution(
            SyncJobState::Failed,
            Some(SyncError::new(SyncErrorCategory::Network, "offline", true)),
        );
        let healthy = execution(SyncJobState::Succeeded, None);
        let mut tracker = SyncAlertTracker::default();
        assert!(
            tracker.observe(&healthy).is_none(),
            "nothing to recover from"
        );
        assert!(tracker.observe(&failed).is_some());
        assert!(tracker.observe(&failed).is_none());
        let recovered = tracker.observe(&healthy).expect("recovery notice");
        assert_eq!(recovered.event, SYNC_RECOVERED);
        assert_eq!(recovered.severity, AlertSeverity::Info);
        assert_eq!(recovered.desktop_title(), "Vulcan sync recovered");
        assert_eq!(recovered.desktop_body(), "Wiki `alpha` syncs again.");
        assert!(recovered
            .log_line()
            .starts_with("level=info event=sync_recovered"));
        assert!(tracker.observe(&healthy).is_none(), "announced once");
        assert!(tracker.observe(&failed).is_some());
        let cancelled = execution(SyncJobState::Cancelled, None);
        assert!(
            tracker.observe(&cancelled).is_none(),
            "a cancelled job does not show that sync works"
        );
        assert!(
            tracker.observe(&failed).is_none(),
            "the same failure after a cancelled job is not news"
        );
        assert!(tracker.observe(&healthy).is_some());

        let primed = SyncAlertTracker::from_retained_jobs(std::slice::from_ref(&failed.job));
        let mut primed = primed;
        assert!(
            primed.observe(&failed).is_none(),
            "daemon restart must not repeat the retained state"
        );
    }

    fn network_job(id: &str) -> SyncJob {
        let mut job = execution(
            SyncJobState::Failed,
            Some(SyncError::new(SyncErrorCategory::Network, "offline", true)),
        )
        .job
        .job;
        job.id = id.to_string();
        job
    }

    #[test]
    fn native_network_count_notifies_once_after_distinct_failures_and_recovery_resets() {
        let config = DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Count,
            network_failure_count: 3,
            ..DaemonNotificationConfig::default()
        };
        let mut policy = NetworkNoticePolicy::new(config);
        let now = Instant::now();
        assert!(policy.observe_at(&network_job("one"), None, now).is_none());
        assert!(policy.observe_at(&network_job("one"), None, now).is_none());
        assert!(policy.observe_at(&network_job("two"), None, now).is_none());
        assert!(policy
            .observe_at(&network_job("three"), None, now)
            .is_none());
        assert!(policy.due_at(now).is_empty(), "held for the group window");
        let third = policy.due_at(now + NETWORK_GROUP_WINDOW).remove(0);
        assert_eq!(third.job_id, "three");
        assert!(policy.reconcile(&third));
        assert!(policy.observe_at(&network_job("four"), None, now).is_none());
        let healthy = execution(SyncJobState::Succeeded, None).job.job;
        assert!(policy.observe_at(&healthy, None, now).is_none());
        assert!(policy.observe_at(&network_job("five"), None, now).is_none());
    }

    #[test]
    fn native_network_duration_fires_while_failure_remains_current() {
        let config = DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Duration,
            network_failure_minutes: 2,
            ..DaemonNotificationConfig::default()
        };
        let mut policy = NetworkNoticePolicy::new(config);
        let now = Instant::now();
        assert!(policy.observe_at(&network_job("one"), None, now).is_none());
        assert!(policy.due_at(now + Duration::from_secs(119)).is_empty());
        assert!(policy.due_at(now + Duration::from_secs(120)).is_empty());
        assert_eq!(
            policy.due_at(now + Duration::from_secs(150))[0].job_id,
            "one"
        );
        assert!(policy.due_at(now + Duration::from_secs(181)).is_empty());
    }

    #[test]
    fn pending_recovery_jobs_do_not_erase_retained_network_streaks() {
        let config = DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Count,
            network_failure_count: 2,
            ..DaemonNotificationConfig::default()
        };
        let failed = SupervisedSyncJob {
            job: network_job("first"),
            triggers: vec![SyncJobTrigger::Poll],
            watch: None,
        };
        let mut queued = failed.clone();
        queued.job.id = "recovery".to_string();
        queued.job.state = SyncJobState::Queued;
        queued.job.error = None;
        let mut policy = NetworkNoticePolicy::new(config);
        policy.prime(&[failed, queued]);
        assert!(policy.observe(&network_job("second"), None).is_none());
        assert_eq!(
            policy.due_at(Instant::now() + NETWORK_GROUP_WINDOW)[0].job_id,
            "second"
        );
    }

    #[test]
    fn retained_desktop_delivery_suppresses_restart_replay_for_same_outage() {
        let config = DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Duration,
            network_failure_minutes: 1,
            ..DaemonNotificationConfig::default()
        };
        let now = Instant::now();
        let mut restarted = NetworkNoticePolicy::new(config);
        let first = network_job("one");
        let next = network_job("two");
        restarted.observe_at(&first, None, now);
        restarted.observe_at(&next, None, now);
        restarted.acknowledge_existing(&SyncAlert::from_job(&first).expect("delivered alert"));
        assert!(restarted.due_at(now + Duration::from_secs(120)).is_empty());
        assert!(restarted
            .observe_at(&network_job("three"), None, now)
            .is_none());
    }

    #[test]
    fn ignored_network_failures_leave_other_native_alerts_visible() {
        let config = DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Ignore,
            ..DaemonNotificationConfig::default()
        };
        let mut policy = NetworkNoticePolicy::new(config);
        let network = network_job("one");
        let reported = SyncAlert::from_job(&network).expect("network alert");
        assert!(policy.observe(&network, Some(&reported)).is_none());
        assert!(!policy.reconcile(&reported));
        let repository = execution(
            SyncJobState::Failed,
            Some(SyncError::new(
                SyncErrorCategory::Repository,
                "bad ref",
                false,
            )),
        )
        .job
        .job;
        let reported = SyncAlert::from_job(&repository).expect("repository alert");
        assert_eq!(policy.observe(&repository, Some(&reported)), Some(reported));
    }

    fn wiki_network_job(wiki: &str, id: &str) -> SyncJob {
        let mut job = network_job(id);
        job.wiki_id = Some(wiki.to_string());
        job
    }

    fn wiki_success(wiki: &str, id: &str) -> (SyncJob, SyncAlert) {
        let mut job = execution(SyncJobState::Succeeded, None).job.job;
        job.wiki_id = Some(wiki.to_string());
        job.id = id.to_string();
        let recovered = SyncAlert::recovered(&job);
        (job, recovered)
    }

    fn fifteen_minutes() -> NetworkNoticePolicy {
        NetworkNoticePolicy::new(DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Duration,
            network_failure_minutes: 15,
            ..DaemonNotificationConfig::default()
        })
    }

    #[test]
    fn a_short_network_blip_and_its_recovery_reach_nobody() {
        let mut policy = fifteen_minutes();
        let now = Instant::now();
        for wiki in ["comics", "games", "grimoire"] {
            let job = wiki_network_job(wiki, &format!("{wiki}-1"));
            let reported = SyncAlert::from_job(&job);
            assert!(policy.observe_at(&job, reported.as_ref(), now).is_none());
        }
        for wiki in ["comics", "games", "grimoire"] {
            let (job, recovered) = wiki_success(wiki, &format!("{wiki}-2"));
            assert!(
                policy
                    .observe_at(&job, Some(&recovered), now + Duration::from_secs(40))
                    .is_none(),
                "no all-clear for a failure nobody heard of"
            );
        }
        assert!(policy.due_at(now + Duration::from_secs(3600)).is_empty());
    }

    #[test]
    fn one_outage_of_several_wikis_is_one_notice_and_one_recovery() {
        let mut policy = fifteen_minutes();
        let now = Instant::now();
        for (offset, wiki) in ["games", "comics", "grimoire"].iter().enumerate() {
            let job = wiki_network_job(wiki, &format!("{wiki}-1"));
            policy.observe_at(&job, None, now + Duration::from_secs(offset as u64));
        }
        let crossed = now + Duration::from_mins(15);
        assert!(policy.due_at(crossed).is_empty());
        assert!(policy.due_at(crossed + Duration::from_secs(2)).is_empty());
        let notices = policy.due_at(crossed + NETWORK_GROUP_WINDOW + Duration::from_secs(2));
        assert_eq!(notices.len(), 1, "{notices:?}");
        let notice = &notices[0];
        assert_eq!(notice.wikis, ["comics", "games", "grimoire"]);
        assert_eq!(notice.wiki_id, "comics");
        assert_eq!(
            notice.desktop_body(),
            "Wikis `comics`, `games`, `grimoire` sync failed (network): offline. They will be retried. Details: `vulcan sync failures <wiki>`."
        );
        assert!(notice.log_line().contains("wiki=comics,games,grimoire "));
        let json = serde_json::to_value(notice).unwrap();
        assert_eq!(json["wikis"][2], "grimoire");

        // Retries in between are not news.
        let later = crossed + Duration::from_mins(5);
        let retry = wiki_network_job("games", "games-2");
        assert!(policy
            .observe_at(&retry, SyncAlert::from_job(&retry).as_ref(), later)
            .is_none());
        assert!(policy.due_at(later + NETWORK_GROUP_WINDOW).is_empty());

        let back = crossed + Duration::from_mins(20);
        for (offset, wiki) in ["grimoire", "comics", "games"].iter().enumerate() {
            let (job, recovered) = wiki_success(wiki, &format!("{wiki}-3"));
            assert!(policy
                .observe_at(
                    &job,
                    Some(&recovered),
                    back + Duration::from_secs(offset as u64)
                )
                .is_none());
        }
        let recovered = policy.due_at(back + NETWORK_GROUP_WINDOW);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].event, SYNC_RECOVERED);
        assert_eq!(
            recovered[0].desktop_body(),
            "Wikis `comics`, `games`, `grimoire` sync again."
        );
    }

    #[test]
    fn a_failure_that_recovers_inside_the_group_window_is_withdrawn() {
        let config = DaemonNotificationConfig {
            network_mode: NetworkNotificationMode::Count,
            network_failure_count: 1,
            ..DaemonNotificationConfig::default()
        };
        let mut policy = NetworkNoticePolicy::new(config);
        let now = Instant::now();
        policy.observe_at(&wiki_network_job("alpha", "one"), None, now);
        let (job, recovered) = wiki_success("alpha", "two");
        assert!(policy
            .observe_at(&job, Some(&recovered), now + Duration::from_secs(5))
            .is_none());
        assert!(policy.due_at(now + Duration::from_mins(10)).is_empty());
    }

    #[test]
    fn failures_that_are_not_network_trouble_pass_at_once() {
        let mut policy = fifteen_minutes();
        let job = execution(
            SyncJobState::Failed,
            Some(SyncError::new(
                SyncErrorCategory::Authentication,
                "denied",
                false,
            )),
        )
        .job
        .job;
        let reported = SyncAlert::from_job(&job).unwrap();
        assert_eq!(policy.observe(&job, Some(&reported)), Some(reported));
        // Its recovery passes too: no network streak held it back.
        let (job, recovered) = wiki_success("alpha", "two");
        assert_eq!(policy.observe(&job, Some(&recovered)), Some(recovered));
    }

    #[test]
    fn desktop_plans_pass_untrusted_values_as_arguments() {
        let alert =
            SyncAlert::from_execution(&execution(SyncJobState::Conflicted, None)).expect("alert");
        for platform in [
            DesktopPlatform::Android,
            DesktopPlatform::Linux,
            DesktopPlatform::MacOs,
            DesktopPlatform::Windows,
        ] {
            let plan = desktop_command(platform, &alert);
            assert!(!plan.program.contains("alpha"));
            assert!(plan.args.iter().any(|argument| argument.contains("alpha")));
        }
    }

    #[test]
    fn termux_plan_uses_android_notification_helper() {
        let alert = SyncAlert::from_execution(&execution(
            SyncJobState::Failed,
            Some(SyncError::new(SyncErrorCategory::Network, "offline", true)),
        ))
        .expect("alert");
        let plan = desktop_command(DesktopPlatform::Android, &alert);

        assert_eq!(plan.program, "termux-notification");
        assert_eq!(
            plan.args,
            [
                "--title",
                "Vulcan sync failed",
                "--content",
                "Wiki `alpha` sync failed (network): offline. It will be retried. Details: `vulcan sync failures alpha`.",
                "--group",
                "vulcan-sync",
                "--priority",
                "high",
            ]
        );
    }
}
