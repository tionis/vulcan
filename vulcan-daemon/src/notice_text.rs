//! The words of a sync notice (`docs/specs/git-sync/sync-notices.md` §6).
//!
//! A notice's title reads `<wiki> on <machine>: <what, in a few words>`, and
//! its body has up to four short lines: what is wrong, that the data is
//! safe, whether it fixes itself, and the one thing to do. Text never
//! carries codes (categories, cause keys, Debug names); commands name only
//! the notice's own wiki, and paths are relative to the wiki.
//!
//! Notices without the problem fields (records an older daemon left in the
//! ledger) keep the wording they were written with; see
//! [`crate::alerts::SyncAlert::desktop_title`].

use crate::alerts::SyncAlert;
use crate::problems::Cause;
use vulcan_sync::{GitBranchPause, SyncErrorCategory};

/// What a mirror-config problem's sample says when the mirror named is the
/// main remote; any other sample means the clone lacks the remote.
pub(crate) const MIRROR_IS_PRIMARY: &str =
    "that is the main remote, so it is not mirrored separately";
/// What a mirror-config problem's sample says when the clone lacks the
/// remote.
pub(crate) const MIRROR_MISSING: &str =
    "this clone has no remote of that name, so nothing is mirrored there";

/// The title of a problem notice, or `None` for a notice without the
/// problem fields.
pub(crate) fn title(alert: &SyncAlert) -> Option<String> {
    let notice = &alert.notice;
    let (machine, cause) = (notice.machine.as_deref()?, notice.cause.as_deref()?);
    let cause = Cause::parse(cause)?;
    let what = what(&cause, alert);
    let lasted = notice.duration_seconds.map(duration);
    let headline = if alert.event == crate::alerts::SYNC_RECOVERED && !stops_sync(&cause) {
        // Sync never stopped for these; only the one part was wrong.
        lasted.map_or_else(
            || format!("{what}, resolved"),
            |lasted| format!("{what}, resolved (after {lasted})"),
        )
    } else if alert.event == crate::alerts::SYNC_RECOVERED {
        lasted.map_or_else(
            || "syncing again".to_string(),
            |lasted| format!("syncing again (after {lasted})"),
        )
    } else if notice.reminder.is_some() {
        lasted.map_or_else(
            || format!("{what}, still stuck"),
            |lasted| format!("{what}, still stuck ({lasted})"),
        )
    } else {
        what
    };
    Some(format!("{} on {machine}: {headline}", wikis(alert)))
}

/// Whether a problem of `cause` holds sync up, so that its end is sync
/// going again; a mirror or a shared identity leaves sync running.
fn stops_sync(cause: &Cause) -> bool {
    !matches!(
        cause,
        Cause::Mirror(_) | Cause::MirrorConfig(_) | Cause::SharedIdentity
    )
}

/// The body of a problem notice, or `None` for a notice without the
/// problem fields.
pub(crate) fn body(alert: &SyncAlert) -> Option<String> {
    let notice = &alert.notice;
    notice.machine.as_deref()?;
    let cause = Cause::parse(notice.cause.as_deref()?)?;
    if alert.event == crate::alerts::SYNC_RECOVERED {
        let what = what(&cause, alert);
        return Some(format!(
            "Cleared: {what}. Nothing to do; sync goes on as before."
        ));
    }
    let lines = lines(&cause, alert);
    Some(
        lines
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// The wiki a notice is about, or for a grouped network notice the wikis.
fn wikis(alert: &SyncAlert) -> String {
    let wikis = alert.wikis();
    match wikis.as_slice() {
        [] => alert.wiki_id.clone(),
        [one] => (*one).to_string(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        [first, second, rest @ ..] => format!("{first}, {second} and {} more", rest.len()),
    }
}

/// The few words after the colon of a title.
fn what(cause: &Cause, alert: &SyncAlert) -> String {
    match cause {
        Cause::BranchPaused => "branch needs you".to_string(),
        Cause::HeadMoved => "sync keeps stopping for a moving branch".to_string(),
        Cause::GitOperation => "a Git operation holds sync up".to_string(),
        Cause::PushRace => "pushes keep losing a race".to_string(),
        Cause::CaptureBusy => "sync keeps finding files being written".to_string(),
        Cause::Network => "cannot reach the remote".to_string(),
        Cause::Failure(category) => {
            let stopped = !alert.retryable;
            match category {
                SyncErrorCategory::Authentication => "the remote refuses access".to_string(),
                SyncErrorCategory::Configuration => "sync is set up wrong".to_string(),
                _ if stopped => "sync stopped".to_string(),
                _ => "sync keeps failing".to_string(),
            }
        }
        Cause::Conflict => "changes conflict".to_string(),
        Cause::Paused => "sync stopped".to_string(),
        Cause::BranchDeferred => "uncommitted edits hold the branch back".to_string(),
        Cause::SharedIdentity => "two checkouts share a device identity".to_string(),
        Cause::MirrorConfig(name) => format!("mirror `{name}` is not set up"),
        Cause::Mirror(name) if rejected(alert) => {
            format!("mirror `{name}` has commits or tags of its own")
        }
        Cause::Mirror(name) => format!("mirror `{name}` is falling behind"),
    }
}

/// Whether a mirror notice is about a mirror that refused the branch for
/// commits of its own, which no later cycle fixes.
fn rejected(alert: &SyncAlert) -> bool {
    alert.notice.mirror_outcome == Some(vulcan_sync::GitMirrorOutcome::Rejected)
}

/// "For 20 min, " when the notice says how long the problem has lasted.
fn for_how_long(alert: &SyncAlert) -> String {
    alert
        .notice
        .duration_seconds
        .filter(|seconds| *seconds >= 60)
        .map_or_else(String::new, |seconds| {
            format!("For {}, ", duration(seconds))
        })
}

/// Capitalizes the first letter, for a sentence that may start with a
/// "For …" prefix or not.
fn sentence(prefix: &str, rest: &str) -> String {
    if !prefix.is_empty() {
        return format!("{prefix}{rest}");
    }
    let mut characters = rest.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + characters.as_str()
    })
}

/// The sample quoted as the cause line: ` (…)` or nothing.
fn quoted(alert: &SyncAlert) -> String {
    alert
        .detail
        .as_deref()
        .map(|detail| detail.trim().trim_end_matches('.'))
        .filter(|detail| !detail.is_empty())
        .map_or_else(String::new, |detail| format!(" ({detail})"))
}

#[allow(clippy::too_many_lines)] // One arm per cause, each a short text.
fn lines(cause: &Cause, alert: &SyncAlert) -> Vec<String> {
    let wiki = &alert.wiki_id;
    let lasted = for_how_long(alert);
    let details = format!("Details: `vulcan sync failures {wiki}`.");
    match cause {
        Cause::BranchPaused => {
            let (why, fix) = branch_pause_text(alert.branch_pause);
            vec![
                why.to_string(),
                "Nothing is lost; sync waits.".to_string(),
                format!("Fix: {fix}"),
            ]
        }
        Cause::HeadMoved => vec![
            sentence(
                &lasted,
                "the checked-out branch kept moving while sync ran.",
            ),
            "Nothing is lost; sync retries each cycle.".to_string(),
            "If a tool keeps switching branches in the wiki, let it finish.".to_string(),
        ],
        Cause::GitOperation => vec![
            sentence(
                &lasted,
                "a merge, rebase or other Git operation has been in progress in the wiki.",
            ),
            "Nothing is lost; sync waits until it ends.".to_string(),
            "Fix: finish or abort it (`git status` in the wiki).".to_string(),
        ],
        Cause::PushRace => vec![
            sentence(&lasted, "another device pushed first each time."),
            "Nothing is lost; sync fetches and retries each cycle.".to_string(),
            details,
        ],
        Cause::CaptureBusy => vec![
            sentence(
                &lasted,
                &format!("files changed while sync captured them{}.", quoted(alert)),
            ),
            "Nothing is lost; sync retries each cycle.".to_string(),
            "If a program writes temporary files here, ignore them in `.gitignore`.".to_string(),
        ],
        Cause::Network => {
            let several = alert.wikis().len() > 1;
            vec![
                sentence(
                    &lasted,
                    &format!("the remote has not answered{}.", quoted(alert)),
                ),
                "Nothing is lost; changes wait here and sync retries each cycle.".to_string(),
                if several {
                    "Check the network or the forge; details: `vulcan sync failures <wiki>`."
                        .to_string()
                } else {
                    format!("Check the network or the forge; details: `vulcan sync failures {wiki}`.")
                },
            ]
        }
        Cause::Failure(category) => {
            let what = failure_words(*category);
            let detail = alert
                .detail
                .as_deref()
                .map(|detail| detail.trim().trim_end_matches('.'))
                .filter(|detail| !detail.is_empty())
                .map_or_else(String::new, |detail| format!(": {detail}"));
            let (safe, fix) = if alert.retryable {
                (
                    "Nothing is lost; sync retries each cycle.".to_string(),
                    details,
                )
            } else {
                (
                    "Nothing is lost; sync waits for you.".to_string(),
                    format!("Fix the cause, then `vulcan sync refresh {wiki}`. {details}"),
                )
            };
            vec![sentence(&lasted, &format!("{what}{detail}.")), safe, fix]
        }
        Cause::Conflict => vec![
            "Changes here and on the remote conflict.".to_string(),
            "Nothing is lost; both sides are kept, and sync waits.".to_string(),
            format!("Fix: resolve the conflict (`vulcan sync status {wiki}` shows it)."),
        ],
        Cause::Paused => vec![
            format!(
                "Sync stopped{}.",
                alert
                    .detail
                    .as_deref()
                    .map(|detail| legacy_pause_words(detail.trim().trim_end_matches('.')))
                    .filter(|detail| !detail.is_empty())
                    .map_or_else(String::new, |detail| format!(": {detail}"))
            ),
            "Nothing is lost; sync waits.".to_string(),
            format!("Details: `vulcan sync status {wiki}`."),
        ],
        Cause::BranchDeferred => vec![
            sentence(
                &lasted,
                "upstream commits have waited because uncommitted edits in the wiki overlap them.",
            ),
            "Nothing is lost; the edits and the commits are both kept.".to_string(),
            "Fix: commit or discard those edits (`git status` in the wiki); sync then goes on by itself."
                .to_string(),
        ],
        Cause::SharedIdentity => vec![
            "This device's remote backup keeps receiving history another checkout wrote: another checkout of this vault here, or another installation with a copy of this device's key, syncs under the same identity.".to_string(),
            "Nothing is lost; both histories are kept each time.".to_string(),
            "Fix: remove the extra checkout, or run `vulcan device replace` on the other installation."
                .to_string(),
        ],
        Cause::MirrorConfig(name) => {
            let primary = alert.detail.as_deref() == Some(MIRROR_IS_PRIMARY);
            vec![
                format!(
                    "`sync.mirrors` lists `{name}`, but {}. The main remote is fine; nothing is lost.",
                    if primary { MIRROR_IS_PRIMARY } else { MIRROR_MISSING }
                ),
                if primary {
                    "Fix: remove it from `sync.mirrors` in `.vulcan/config.local.toml`.".to_string()
                } else {
                    format!(
                        "Fix: add the remote (`git remote add {name} <url>` in the wiki), or remove it from `sync.mirrors` in `.vulcan/config.local.toml`."
                    )
                },
            ]
        }
        Cause::Mirror(name) if rejected(alert) => vec![
            sentence(
                &lasted,
                &format!("mirror `{name}` has refused an update: it holds commits or a tag the main remote lacks, and sync never force-pushes."),
            ),
            "The main remote is fine; nothing is lost.".to_string(),
            format!(
                "Fix: reconcile `{name}` by hand: fetch it, bring its own commits into the branch or drop them there, and delete any tag that differs from the main remote's, so it can take the update."
            ),
        ],
        Cause::Mirror(name) => vec![
            sentence(
                &lasted,
                &format!("mirror `{name}` has not received what the main remote has{}.", quoted(alert)),
            ),
            "The main remote is fine; nothing is lost. A mirror with commits of its own is never force-pushed."
                .to_string(),
            format!("See its error with `vulcan sync run {wiki}`."),
        ],
    }
}

/// The words for a pause detail an older daemon retained, which may be the
/// bare Debug name of its reason (`HeadMoved`); an unknown name says
/// nothing.
fn legacy_pause_words(detail: &str) -> &str {
    match detail {
        "HeadMoved" => "the branch moved while sync ran",
        "OperationInProgress" => "a Git operation is in progress",
        "BranchPaused" => "the branch needs you",
        name if !name.contains(' ')
            && name.chars().next().is_some_and(char::is_uppercase)
            && name.chars().skip(1).any(char::is_uppercase)
            && name.chars().all(char::is_alphanumeric) =>
        {
            ""
        }
        words => words,
    }
}

/// Why a branch paused and what fixes it.
fn branch_pause_text(pause: Option<GitBranchPause>) -> (&'static str, &'static str) {
    match pause {
        Some(GitBranchPause::SharedCommits) => (
            "Local commits are also on another branch or worktree, and a rebase would leave them behind.",
            "rebase or delete that branch, or merge (`git pull --no-rebase && git push` in the wiki).",
        ),
        Some(GitBranchPause::MergeCommits) => (
            "Local commits include merges that a rebase would flatten.",
            "merge (`git pull --no-rebase && git push` in the wiki).",
        ),
        Some(GitBranchPause::InteractiveRebase) => (
            "Git is set to rebase interactively when pulling, which needs a person.",
            "run `git pull` in the wiki, finish the rebase, then `git push`.",
        ),
        Some(GitBranchPause::FastForwardOnly) => (
            "The branch and its upstream both have new commits, and only fast-forwards are allowed.",
            "run `git pull --rebase && git push` in the wiki.",
        ),
        Some(GitBranchPause::UnrelatedHistory) => (
            "The upstream history was rewritten (a force-pushed rewrite), so the branch shares no commit with it.",
            "if the local commits are upstream in rewritten form, keep a backup branch and run `git reset --keep @{upstream}` in the wiki; otherwise carry the changes over by hand.",
        ),
        Some(GitBranchPause::OtherBranch) => (
            "The branch set in `git.branch` is not checked out, and sync does not switch branches.",
            "check that branch out in the wiki (`git switch <branch>`), or change or unset `git.branch`.",
        ),
        Some(GitBranchPause::RebaseConflict | GitBranchPause::MergeConflict) => (
            "Combining the local commits with the upstream conflicted, and the attempt was undone.",
            "run `git pull --rebase` in the wiki, resolve the conflicts, then `git push`.",
        ),
        None => (
            "Local commits could not be combined with the upstream automatically.",
            "run `git pull --rebase && git push` in the wiki, resolving any conflict.",
        ),
    }
}

/// A failure's category in words.
fn failure_words(category: SyncErrorCategory) -> &'static str {
    match category {
        SyncErrorCategory::Configuration => "the sync configuration cannot be used",
        SyncErrorCategory::Authentication => "the remote refused the credentials",
        SyncErrorCategory::Network => "the remote could not be reached",
        SyncErrorCategory::Repository => "Git could not complete the sync",
        SyncErrorCategory::Conflict => "changes conflict",
        SyncErrorCategory::Cancelled => "sync was cancelled",
        SyncErrorCategory::Busy => "the repository was busy",
        SyncErrorCategory::Invariant => "Git returned something sync cannot use",
        SyncErrorCategory::Io => "reading or writing files failed",
        SyncErrorCategory::Observer => "watching the wiki for changes failed",
        SyncErrorCategory::Unsupported => "this setup is not supported",
        SyncErrorCategory::Unknown => "sync failed",
    }
}

/// A duration in a few words: `45 s`, `20 min`, `2 h 10 min`, `3 days`.
pub(crate) fn duration(seconds: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    if seconds < MINUTE {
        format!("{seconds} s")
    } else if seconds < HOUR {
        format!("{} min", seconds / MINUTE)
    } else if seconds < DAY {
        let (hours, minutes) = (seconds / HOUR, seconds % HOUR / MINUTE);
        if minutes == 0 {
            format!("{hours} h")
        } else {
            format!("{hours} h {minutes} min")
        }
    } else {
        let days = seconds / DAY;
        if days == 1 {
            "1 day".to_string()
        } else {
            format!("{days} days")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{AlertSeverity, SyncNoticeFields};
    use crate::problems::ProblemClass;
    use vulcan_sync::SyncJobState;

    fn notice(cause: &str, retryable: bool, detail: Option<&str>) -> SyncAlert {
        SyncAlert {
            version: 1,
            event: "sync_failed".to_string(),
            severity: AlertSeverity::Warning,
            job_id: "job-1".to_string(),
            wiki_id: "grimoire".to_string(),
            state: SyncJobState::Failed,
            category: None,
            retryable,
            reason: None,
            branch_pause: None,
            detail: detail.map(str::to_string),
            wikis: Vec::new(),
            notice: SyncNoticeFields {
                notice_id: Some("01J00000000000000000000000:opened".to_string()),
                class: Some(ProblemClass::Persisting),
                cause: Some(cause.to_string()),
                machine: Some("enterprise".to_string()),
                opened_unix_seconds: Some(0),
                failing_cycles: Some(3),
                duration_seconds: Some(20 * 60),
                reminder: None,
                mirror_outcome: None,
                opened_by: Vec::new(),
            },
        }
    }

    fn rendered(alert: &SyncAlert) -> String {
        format!(
            "{}\n{}",
            title(alert).expect("title"),
            body(alert).expect("body")
        )
    }

    #[test]
    #[allow(clippy::too_many_lines, reason = "one expected text per cause")]
    fn every_recognized_cause_reads_in_the_fixed_shape() {
        let mut cases = vec![
            (
                notice("capture-busy", true, Some("pinterest_e1.png.part vanished")),
                "grimoire on enterprise: sync keeps finding files being written\n\
                 For 20 min, files changed while sync captured them (pinterest_e1.png.part vanished).\n\
                 Nothing is lost; sync retries each cycle.\n\
                 If a program writes temporary files here, ignore them in `.gitignore`.",
            ),
            (
                notice("head-moved", true, None),
                "grimoire on enterprise: sync keeps stopping for a moving branch\n\
                 For 20 min, the checked-out branch kept moving while sync ran.\n\
                 Nothing is lost; sync retries each cycle.\n\
                 If a tool keeps switching branches in the wiki, let it finish.",
            ),
            (
                notice("git-operation", true, None),
                "grimoire on enterprise: a Git operation holds sync up\n\
                 For 20 min, a merge, rebase or other Git operation has been in progress in the wiki.\n\
                 Nothing is lost; sync waits until it ends.\n\
                 Fix: finish or abort it (`git status` in the wiki).",
            ),
            (
                notice("push-race", true, None),
                "grimoire on enterprise: pushes keep losing a race\n\
                 For 20 min, another device pushed first each time.\n\
                 Nothing is lost; sync fetches and retries each cycle.\n\
                 Details: `vulcan sync failures grimoire`.",
            ),
            (
                notice("network", true, Some("could not resolve host")),
                "grimoire on enterprise: cannot reach the remote\n\
                 For 20 min, the remote has not answered (could not resolve host).\n\
                 Nothing is lost; changes wait here and sync retries each cycle.\n\
                 Check the network or the forge; details: `vulcan sync failures grimoire`.",
            ),
            (
                notice(
                    "failure:invariant",
                    true,
                    Some("tree output exceeds the 16777216 byte limit"),
                ),
                "grimoire on enterprise: sync keeps failing\n\
                 For 20 min, Git returned something sync cannot use: tree output exceeds the 16777216 byte limit.\n\
                 Nothing is lost; sync retries each cycle.\n\
                 Details: `vulcan sync failures grimoire`.",
            ),
            (
                notice("failure:repository", false, Some("bad object HEAD")),
                "grimoire on enterprise: sync stopped\n\
                 For 20 min, Git could not complete the sync: bad object HEAD.\n\
                 Nothing is lost; sync waits for you.\n\
                 Fix the cause, then `vulcan sync refresh grimoire`. Details: `vulcan sync failures grimoire`.",
            ),
            (
                notice("failure:authentication", false, None),
                "grimoire on enterprise: the remote refuses access\n\
                 For 20 min, the remote refused the credentials.\n\
                 Nothing is lost; sync waits for you.\n\
                 Fix the cause, then `vulcan sync refresh grimoire`. Details: `vulcan sync failures grimoire`.",
            ),
            (
                notice("failure:configuration", false, Some("unknown key `sync.foo`")),
                "grimoire on enterprise: sync is set up wrong\n\
                 For 20 min, the sync configuration cannot be used: unknown key `sync.foo`.\n\
                 Nothing is lost; sync waits for you.\n\
                 Fix the cause, then `vulcan sync refresh grimoire`. Details: `vulcan sync failures grimoire`.",
            ),
            (
                notice("conflict", false, None),
                "grimoire on enterprise: changes conflict\n\
                 Changes here and on the remote conflict.\n\
                 Nothing is lost; both sides are kept, and sync waits.\n\
                 Fix: resolve the conflict (`vulcan sync status grimoire` shows it).",
            ),
            (
                notice("paused", false, Some("sync paused for a reason")),
                "grimoire on enterprise: sync stopped\n\
                 Sync stopped: sync paused for a reason.\n\
                 Nothing is lost; sync waits.\n\
                 Details: `vulcan sync status grimoire`.",
            ),
            (
                notice("branch-deferred", false, None),
                "grimoire on enterprise: uncommitted edits hold the branch back\n\
                 For 20 min, upstream commits have waited because uncommitted edits in the wiki overlap them.\n\
                 Nothing is lost; the edits and the commits are both kept.\n\
                 Fix: commit or discard those edits (`git status` in the wiki); sync then goes on by itself.",
            ),
            (
                notice("shared-identity", false, None),
                "grimoire on enterprise: two checkouts share a device identity\n\
                 This device's remote backup keeps receiving history another checkout wrote: another checkout of this vault here, or another installation with a copy of this device's key, syncs under the same identity.\n\
                 Nothing is lost; both histories are kept each time.\n\
                 Fix: remove the extra checkout, or run `vulcan device replace` on the other installation.",
            ),
            (
                notice("mirror-config:crucible", false, Some(MIRROR_MISSING)),
                "grimoire on enterprise: mirror `crucible` is not set up\n\
                 `sync.mirrors` lists `crucible`, but this clone has no remote of that name, so nothing is mirrored there. The main remote is fine; nothing is lost.\n\
                 Fix: add the remote (`git remote add crucible <url>` in the wiki), or remove it from `sync.mirrors` in `.vulcan/config.local.toml`.",
            ),
            (
                notice("mirror-config:origin", false, Some(MIRROR_IS_PRIMARY)),
                "grimoire on enterprise: mirror `origin` is not set up\n\
                 `sync.mirrors` lists `origin`, but that is the main remote, so it is not mirrored separately. The main remote is fine; nothing is lost.\n\
                 Fix: remove it from `sync.mirrors` in `.vulcan/config.local.toml`.",
            ),
            (
                notice("mirror:backup", true, Some("connection refused")),
                "grimoire on enterprise: mirror `backup` is falling behind\n\
                 For 20 min, mirror `backup` has not received what the main remote has (connection refused).\n\
                 The main remote is fine; nothing is lost. A mirror with commits of its own is never force-pushed.\n\
                 See its error with `vulcan sync run grimoire`.",
            ),
            (
                SyncAlert {
                    notice: SyncNoticeFields {
                        mirror_outcome: Some(vulcan_sync::GitMirrorOutcome::Rejected),
                        ..notice("mirror:backup", true, Some("rejected")).notice
                    },
                    ..notice("mirror:backup", true, Some("rejected"))
                },
                "grimoire on enterprise: mirror `backup` has commits or tags of its own\n\
                 For 20 min, mirror `backup` has refused an update: it holds commits or a tag the main remote lacks, and sync never force-pushes.\n\
                 The main remote is fine; nothing is lost.\n\
                 Fix: reconcile `backup` by hand: fetch it, bring its own commits into the branch or drop them there, and delete any tag that differs from the main remote's, so it can take the update.",
            ),
        ];
        let pauses = [
            (
                Some(GitBranchPause::SharedCommits),
                "Local commits are also on another branch or worktree, and a rebase would leave them behind.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: rebase or delete that branch, or merge (`git pull --no-rebase && git push` in the wiki).",
            ),
            (
                Some(GitBranchPause::MergeCommits),
                "Local commits include merges that a rebase would flatten.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: merge (`git pull --no-rebase && git push` in the wiki).",
            ),
            (
                Some(GitBranchPause::InteractiveRebase),
                "Git is set to rebase interactively when pulling, which needs a person.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: run `git pull` in the wiki, finish the rebase, then `git push`.",
            ),
            (
                Some(GitBranchPause::FastForwardOnly),
                "The branch and its upstream both have new commits, and only fast-forwards are allowed.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: run `git pull --rebase && git push` in the wiki.",
            ),
            (
                Some(GitBranchPause::UnrelatedHistory),
                "The upstream history was rewritten (a force-pushed rewrite), so the branch shares no commit with it.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: if the local commits are upstream in rewritten form, keep a backup branch and run `git reset --keep @{upstream}` in the wiki; otherwise carry the changes over by hand.",
            ),
            (
                Some(GitBranchPause::OtherBranch),
                "The branch set in `git.branch` is not checked out, and sync does not switch branches.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: check that branch out in the wiki (`git switch <branch>`), or change or unset `git.branch`.",
            ),
            (
                Some(GitBranchPause::RebaseConflict),
                "Combining the local commits with the upstream conflicted, and the attempt was undone.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: run `git pull --rebase` in the wiki, resolve the conflicts, then `git push`.",
            ),
            (
                None,
                "Local commits could not be combined with the upstream automatically.\n\
                 Nothing is lost; sync waits.\n\
                 Fix: run `git pull --rebase && git push` in the wiki, resolving any conflict.",
            ),
        ];
        let mut expected_pauses = Vec::new();
        for (pause, text) in pauses {
            let mut alert = notice("branch-paused", false, Some("branch lane paused"));
            alert.branch_pause = pause;
            expected_pauses.push((
                alert,
                format!("grimoire on enterprise: branch needs you\n{text}"),
            ));
        }
        for (alert, expected) in cases.drain(..) {
            assert_eq!(rendered(&alert), expected);
            assert_no_codes(&alert);
        }
        for (alert, expected) in expected_pauses {
            assert_eq!(rendered(&alert), expected);
            assert_no_codes(&alert);
        }
    }

    fn assert_no_codes(alert: &SyncAlert) {
        let text = rendered(alert);
        for code in [
            "BranchPaused",
            "failure:",
            "capture-busy",
            "(network)",
            "(invariant)",
            "(repository)",
            "SharedCommits",
            "FastForwardOnly",
            "/home/",
            "job-1",
            "01J00000000000000000000000",
        ] {
            assert!(!text.contains(code), "`{code}` in {text}");
        }
    }

    #[test]
    fn fixed_and_reminder_notices_say_how_long() {
        let mut fixed = notice("capture-busy", true, None);
        fixed.event = crate::alerts::SYNC_RECOVERED.to_string();
        fixed.notice.duration_seconds = Some(2 * 3600 + 10 * 60);
        assert_eq!(
            rendered(&fixed),
            "grimoire on enterprise: syncing again (after 2 h 10 min)\n\
             Cleared: sync keeps finding files being written. Nothing to do; sync goes on as before."
        );
        let mut reminder = notice("branch-paused", false, None);
        reminder.event = crate::alerts::SYNC_REMINDER.to_string();
        reminder.notice.reminder = Some(3);
        reminder.notice.duration_seconds = Some(3 * 86_400 + 600);
        assert_eq!(
            title(&reminder).expect("title"),
            "grimoire on enterprise: branch needs you, still stuck (3 days)"
        );
    }

    #[test]
    fn a_problem_that_never_stopped_sync_is_resolved_not_syncing_again() {
        for (cause, what) in [
            ("mirror-config:crucible", "mirror `crucible` is not set up"),
            ("mirror:backup", "mirror `backup` is falling behind"),
            ("shared-identity", "two checkouts share a device identity"),
        ] {
            let mut fixed = notice(cause, true, None);
            fixed.event = crate::alerts::SYNC_RECOVERED.to_string();
            fixed.notice.duration_seconds = Some(2 * 3600);
            assert_eq!(
                title(&fixed).expect("title"),
                format!("grimoire on enterprise: {what}, resolved (after 2 h)")
            );
        }
    }

    #[test]
    fn a_legacy_pause_never_shows_a_debug_name() {
        for (detail, words) in [
            (
                "HeadMoved",
                "Sync stopped: the branch moved while sync ran.",
            ),
            (
                "OperationInProgress",
                "Sync stopped: a Git operation is in progress.",
            ),
            ("SomethingNew", "Sync stopped."),
            ("the tree is locked", "Sync stopped: the tree is locked."),
        ] {
            let mut reminder = notice("paused", true, Some(detail));
            reminder.event = crate::alerts::SYNC_REMINDER.to_string();
            reminder.notice.reminder = Some(1);
            let body = body_of(&reminder);
            assert_eq!(body.lines().next(), Some(words), "{body}");
        }
    }

    #[test]
    fn a_grouped_network_notice_names_its_wikis_and_no_one_wiki_command() {
        let mut grouped = notice("network", true, None);
        grouped.wikis = vec![
            "comics".to_string(),
            "games".to_string(),
            "grimoire".to_string(),
            "pictures".to_string(),
        ];
        grouped.wiki_id = "comics".to_string();
        let text = rendered(&grouped);
        assert!(
            text.starts_with("comics, games and 2 more on enterprise: cannot reach the remote"),
            "{text}"
        );
        assert!(text.contains("`vulcan sync failures <wiki>`"), "{text}");
    }

    #[test]
    fn narrowing_for_a_reader_keeps_every_fix_line() {
        let mut grouped = notice("network", true, None);
        grouped.wikis = vec!["comics".to_string(), "games".to_string()];
        grouped.wiki_id = "comics".to_string();
        let narrowed = grouped.narrowed(&["games"]).expect("one wiki left");
        let body = body(&narrowed).expect("body");
        assert_eq!(
            body.lines().last(),
            Some("Check the network or the forge; details: `vulcan sync failures games`.")
        );
        let single = notice("branch-paused", false, None);
        assert_eq!(
            body_of(&single.narrowed(&["grimoire"]).expect("kept")),
            body_of(&single)
        );
    }

    fn body_of(alert: &SyncAlert) -> String {
        body(alert).expect("body")
    }

    #[test]
    fn notices_without_problem_fields_keep_their_words() {
        let mut legacy = notice("network", true, None);
        legacy.notice = SyncNoticeFields::default();
        assert!(title(&legacy).is_none());
        assert!(body(&legacy).is_none());
        assert_eq!(legacy.desktop_title(), "Vulcan sync failed");
    }

    #[test]
    fn durations_read_in_a_few_words() {
        assert_eq!(duration(45), "45 s");
        assert_eq!(duration(20 * 60), "20 min");
        assert_eq!(duration(2 * 3600), "2 h");
        assert_eq!(duration(2 * 3600 + 600), "2 h 10 min");
        assert_eq!(duration(86_400 + 5), "1 day");
        assert_eq!(duration(3 * 86_400), "3 days");
    }
}
