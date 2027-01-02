//! Secret-minimal daemon attention events and local delivery.

use crate::sync::DaemonSyncExecution;
use serde::{Deserialize, Serialize};

use std::io;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use vulcan_sync::{SyncErrorCategory, SyncJobState};

const DESKTOP_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// What the mirror's last push did, on a `mirror:<name>` notice:
    /// `rejected` (it has commits or a tag of its own) or `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_outcome: Option<vulcan_sync::GitMirrorOutcome>,
    /// On a fixed notice, the problem keys (the part of a notice id before
    /// its last `:`) now really closed: no problem left open is known under
    /// them. A problem's own key, and the key of the notice that opened it,
    /// which for a member of a grouped opening (one network outage of
    /// several wikis) is the group's and so another member's. A group's key
    /// is closed only by its last member's fix. A receiver settles exactly
    /// these; absent (an older daemon), the notice's own key; empty,
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closes: Option<Vec<String>>,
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

    /// The notice's title: `<wiki> on <machine>: …` for a problem notice,
    /// the older words for a record an older daemon left.
    pub(crate) fn desktop_title(&self) -> String {
        crate::notice_text::title(self).unwrap_or_else(|| self.legacy_title().to_string())
    }

    fn legacy_title(&self) -> &'static str {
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

    /// The notice's body, in the fixed shape for a problem notice.
    pub(crate) fn desktop_body(&self) -> String {
        crate::notice_text::body(self).unwrap_or_else(|| self.legacy_body())
    }

    fn legacy_body(&self) -> String {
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
                Some(Pause::OtherBranch) => (
                    "the branch set in `git.branch` is not checked out, and sync does not switch branches",
                    "Check that branch out in the wiki (`git switch <branch>`), or change or unset `git.branch`",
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
                "Wiki `{wiki}`: a mirror remote has not received what the primary remote has for over {minutes} minutes; the primary remote is unaffected. Run `vulcan sync run {wiki}` to see each mirror's error; a mirror with commits of its own is never force-pushed.",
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
    let title = alert.desktop_title();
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
    fn a_typed_branch_pause_or_its_legacy_name_marks_a_paused_branch() {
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
