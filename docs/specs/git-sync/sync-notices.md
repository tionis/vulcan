# Sync notices: tell a person only what needs them, in their words

Status: implemented (2026-12-20; draft 3 after two adversarial reviews against the code); §13
records where the implementation chose among readings. It revises the
attention notices of [daemon-runtime.md](daemon-runtime.md): the paragraph on quiet daemons,
`sync_recovered` and the network policy. The delivery ledger changes its key (§7). Sinks,
permission checks and retries are unchanged.

Decided (Eric, 2026-12-20):
- self-healing failures notify after 15 minutes;
- open problems are reminded daily;
- a notified problem gets a "syncing again" notice when it clears.

## 1. Why

Notices from a sync daemon reach a person on Telegram, ntfy, a webhook or the desktop. A week of
them on two machines showed:

- **Most need nobody.**
  - A pause because a commit landed mid-cycle (`HeadMoved`) was followed by "recovered" a
    minute later.
  - So was a push that lost a race ("remote advanced first").
  - A download writing `*.part` files made `pictures` alternate between "failed (busy)" and
    "failed (repository)" every minute for five minutes: ten messages about something that
    fixed itself. Since commit f0073b67 a vanishing file counts as a changed tree at the source.
- **Some repeat forever.**
  - "A mirror remote is falling behind" arrived every night at 03:34–03:39 for `grimoire` and
    `mimir`.
  - The mirror streak lives in memory, and the self-update timer restarts the daemon at about
    03:04.
  - The cause never changed (`sync.mirrors = ["crucible"]` with no such remote), and the notice
    never named it.
  - A still-paused branch probably re-notifies after every restart too:
    - `SyncAlert::from_job` looks for a detail starting "branch lane paused";
    - daemon jobs carry `BranchPaused`;
    - so the primed fingerprint differs from the live one (alerts.rs, `from_job` and `prime`).
- **They speak in internals.**
  - The text shows reason codes, bracketed categories, raw Git stderr, and "Details:
    `vulcan sync failures grimoire`".
  - That command printed a bare `BranchPaused`, because the pause detail is lost: the daemon
    stores the pause reason's Debug name in `status.detail`.
- **They don't say what matters:**
  - is anything at risk;
  - will it fix itself;
  - the one thing to do.

## 2. Principles

1. **A notice is for a person who has to act, or whose problem has not gone away.**
   - What the daemon fixes by itself stays out of the sinks.
   - The journal, the failure log, `vulcan sync status` and `daemon alert-status` still record
     every attempt.
2. **One problem, one notice.**
   - A problem is (wiki, cause).
   - It is opened once, reminded rarely, and closed once, across daemon restarts.
3. **"Fixed" only follows a notice,** and says how long the problem lasted.
4. **Plain words in a fixed shape.** Every notice says, in order:
   - what is wrong;
   - whether data is safe;
   - whether it fixes itself;
   - the one thing to do.

   No reason codes, enum names or job IDs appear in the text. At most one shortened quote of
   an error appears, and only when it names the cause.

## 3. Classes

| Class | Meaning | Notice |
|---|---|---|
| `needs-you` | Sync, or a part of it (a mirror), stays stuck until a person acts. | When the cycle that shows it ends. |
| `persisting` | Retryable, expected to heal, but has not. | Once it has lasted `notifications.transient_minutes` (default 15) **and** spans at least 2 failing cycles. |
| `quiet` | Needs nobody. | Never; logged only. |

Retryable does not mean self-healing. The lane marks every branch failure `Repository` and
retryable, including hook refusals and bad `pull.ff` values. So nothing retryable is `quiet`,
and `persisting` problems older than a day are reminded (§5).

Classification uses typed fields, never message text. Fields to add are marked **new**.

| Outcome | Class | Cause key | Typed source |
|---|---|---|---|
| Paused by request, held back (battery, metered) | `quiet` | — | as today |
| Branch pause: shared commits, merge commits, interactive rebase, ff-only, unrelated history, rebase or merge conflict | `needs-you` | `branch-paused` | `GitBranchPause` on the lane; **new**: also on `SyncJobStatus` as a typed `pause` (replacing the Debug string) |
| `HeadMoved` pause | `persisting` | `head-moved` | `GitSyncPauseReason` from the report; **new** on the job status |
| `OperationInProgress` (a rebase or merge running in the checkout) | `persisting` | `git-operation` | same |
| Lost push race | `persisting` | `push-race` | **new** `GitBranchPushOutcome::RemoteAdvanced` on the lane, instead of the `push_detail` string |
| Worktree changed repeatedly | `persisting` | `capture-busy` | `GitEngineError::WorktreeChanged` (busy) |
| Network | `persisting` under `network_*` (§8) | `network` | `SyncErrorCategory::Network` |
| Other retryable failure | `persisting` | `failure:<category>` | category + retryable |
| Non-retryable failure, conflict | `needs-you` | `failure:<category>` / `conflict` | as today |
| Branch deferred by overlapping edits | `needs-you` after 30 min (as today) | `branch-deferred` | lane `Deferred` |
| Shared device identity (3 foreign bridges in a run) | `needs-you` | `shared-identity` | as today |
| Mirror listed but no such remote, or mirror is the primary | `needs-you` | `mirror-config:<name>` | **new**: the local check doctor's `git.mirrors` already does, run every cycle (also when the cycle failed or paused and mirrors were skipped), reported in a **new** `mirror_config` list on the branch lane beside `mirrors`, so the four `GitMirrorOutcome` values stay as they are |
| Mirror fails (`Failed`) or refuses (`Rejected`: it has commits or a tag of its own, never forced), for the branch, the mirrored device backup, or the mirrored tags | `persisting`, with the mirror's own 30-minute threshold (as today) instead of `transient_minutes` | `mirror:<name>` | `GitMirrorOutcome` of the first failing part (`GitMirrorPush::problem`); the wording for `Rejected` says to reconcile the mirror by hand |

`failure:<category>` is classified each cycle. If a problem's latest failure is non-retryable,
it is `needs-you`, and an upgrade from `persisting` notifies at once.

## 4. Problems

The tracker keeps, per wiki and cause key, a problem with:

- `opened` and `last_failed` (wall-clock), and `failing_cycles`;
- `notified` (the notice id that opened it, if any) and `last_reminded`;
- `sample`: the newest one-line detail.

Problems are stored in `<state>/daemon/problems.json`, beside the delivery ledger, owner-only,
written atomically. This file **replaces** the three sources of truth today:

- `SyncAlertTracker::from_retained_jobs`;
- `NetworkNoticePolicy::prime`;
- `reconcile_retained_jobs`.

If the file is missing or unreadable, the daemon seeds it from retained jobs. A seeded
`needs-you` problem counts as already notified, never as news, so a restart never sends anything
by itself; a seeded `persisting` problem opens at seeding, unnotified, and notifies only once it
lasts like any other. It gets a synthetic notice id (`<problem id>:seeded`), and its reminder clock starts
at seeding.

**Write order:**
- The ledger record of a notice is written before `notified` is set in `problems.json`.
- At startup, a `notified` id the ledger does not hold is enqueued again, but only if it was set
  in the last ten minutes and is not a `:seeded` id. The ledger never trims the opening record
  of a problem that is still open.

A crash between the two writes therefore loses no notice, and repeats at most one.

**Each cause has its own resolution**, because several coexist with a succeeded job:

| Cause | Resolved when |
|---|---|
| `failure:*`, `capture-busy`, `network`, `conflict`, `head-moved`, `git-operation`, `push-race` | the wiki's job succeeds |
| `branch-paused` | the lane is no longer paused |
| `branch-deferred` | the lane is no longer deferred |
| `mirror:<name>` | that mirror is current |
| `mirror-config:<name>` | the mirror is configured (remote present) or removed from `sync.mirrors` |
| `shared-identity` | 24 hours after its `last_failed` (the last foreign bridge), across restarts; the 3-in-a-run trigger stays |

**Gone wikis.** Problems of a wiki no longer registered are dropped silently, at startup and
when device configuration is applied. While a wiki is paused by request, its problems are kept
but not reminded.

A resolved problem that was notified sends one "fixed" notice. An unnotified one is dropped.
When a problem resolves, its notices not yet delivered to a sink (an opening, reminders) are
retired for that sink. "Fixed" goes only to sinks that received the opening, so a sink back
after an outage does not get a burst.

**Thresholds are checked on finished jobs.** A `persisting` problem notifies on the failing
job that leaves it with:

- at least 2 failing cycles, and
- `last_failed − opened ≥ transient_minutes`.

The evidence is therefore never older than the latest cycle. Network keeps today's 30-second
tick under `network_mode = "duration"`. The busy failure that `enqueue_busy_recovery` retries
at once counts as a cycle, but it cannot satisfy the time rule alone.

## 5. Reminders

- A notified problem still open is reminded every 24 hours from its last notice: from
  `notified`, then from `last_reminded`. Both persist, so restarts don't shift reminders to the
  restart hour.
- A reminder says how long the problem has lasted.
- `notifications.reminders = false` turns reminders off.

## 6. Wording

- **Title:** `<wiki> on <machine>: <what, in a few words>`.
  - `<machine>` is the daemon's device name.
  - A fixed notice reads `… syncing again (after 2 h 10 min)`.
  - A reminder reads `… still stuck (3 days)`.
- **Body:** up to four short lines, in the order of principle 4.
  - Commands are wiki-neutral or name only that one wiki. Each notice is about one wiki, so
    Telegram narrowing never cuts a fix line.
  - Paths are relative to the wiki (`.vulcan/config.local.toml`), never absolute.
- **Severity:**
  - `error`: `needs-you` while sync is stopped;
  - `warning`: `needs-you` while sync goes on (a mirror, a deferral), and `persisting`;
  - `info`: fixed.

Examples:

> **grimoire on enterprise: mirror `crucible` is not set up**
> `sync.mirrors` lists `crucible`, but this clone has no remote of that name, so nothing is mirrored there. The main remote is fine; nothing is lost.
> Fix: add the remote (`git remote add crucible <url>` in the wiki), or remove it from `sync.mirrors` in `.vulcan/config.local.toml`.

> **pictures on normandy: sync keeps finding files being written**
> For 20 minutes, files changed while sync captured them (e.g. `…/pinterest_e1_…png.part`). Nothing is lost; sync retries each cycle.
> If a program writes temporary files here, ignore them in `.gitignore`.

> **grimoire on enterprise: branch needs you**
> Local commits are also on another branch or worktree, and a rebase would leave them behind. Nothing is lost; sync waits.
> Fix: rebase or delete that branch, or merge (`git pull --no-rebase && git push` in the wiki).

Today's per-pause advice stays and is reworded to this shape. The fallback names the state in
words ("sync stopped", "sync keeps failing"), quotes the cause line, and points to `vulcan sync
failures <wiki>`, which now prints the detail (§9).

Grouping across wikis is kept only for the existing network case, since one forge outage hits
every wiki. A grouped notice uses the first member problem's id, and every member records it as
its `notified`. Every other notice is about one wiki.

## 7. Events and the ledger

- **Notice IDs.** Each notice has an id: `<problem id>:<opened|reminder-N|fixed>`, where the
  problem id is a ULID made when the problem opens.
  - It replaces `job_id` as the ledger key and in the webhook `Idempotency-Key`
    (`vulcan-sync-notice-<id>`).
  - A job can then open one problem and fix another without one being dropped.
  - `job_id` stays in the event as the latest job's id.
- **Event version stays 1.** New fields are optional and additive:
  - `notice_id`, `class`, `cause`, `machine`, `opened_unix_seconds`, `failing_cycles`;
  - `duration_seconds` on fixed notices;
  - `reminder` (N);
  - `mirror_outcome` (`rejected` or `failed`) on mirror notices;
  - `closes` on fixed notices: the problem keys (a notice id's part before its last `:`) now
    really closed, because no problem left open is known under them: the fixed problem's own key
    and its opening's, which for a member of a grouped opening is the group's, and so another
    member's. A group's key is closed only by its last member's fix. A receiver settles exactly
    these keys; absent (an older daemon), the notice's own key; empty, nothing. At most 512.

  Event names: `sync_failed`, `sync_conflicted`, `sync_paused`, `sync_branch_paused`, the
  mirror, deferral and identity events, and `sync_recovered` for fixed. The one new name is
  `sync_reminder`.
- **A new ledger file.** Sync notices are recorded in `<state>/daemon/notices.json`, keyed by
  notice id. `alert-delivery.json` keeps route events and the records already in it, and
  receives no new sync records.
  - An older binary after a rollback never reads the new file. It sees an old-format ledger it
    accepts, so notices keep working with today's behaviour.
  - Today's loader rejects a whole ledger for an unknown event name or a repeated `job_id`.
    Both would happen if the new records went into the old file.
- `daemon alert-status` shows the notice id (and the latest job id) for pending sync notices.

## 8. Configuration

| Key | Default | Meaning |
|---|---|---|
| `transient_minutes` | 15 | How long a `persisting` problem must last (with at least 2 failing cycles). |
| `reminders` | true | Daily reminders of notified, still-open problems. |

The `network_mode`, `network_failure_count` and `network_failure_minutes` keys stay. They apply
to the `network` cause only, with their current meaning. With `network_mode = "duration"` (the
default) only the time counts, as today. `ignore` remains possible for network only: an
outage on a laptop is not news, but every other cause eventually is.

## 9. `vulcan sync failures` and `status`

- Failure records carry the typed pause and its detail, so `sync failures` never prints a bare
  code.
- `vulcan sync status` lists open problems with class, since when, whether notified, and the
  fix line, and its JSON adds them as an optional `problems` array (`wiki_id`, `cause`,
  `class`, `opened_unix_ms`, `notified`, `what`, `fix`). The advice is then on the machine, too.

## 10. Out of scope

- **Termux jobs.** They use their own generated script and wording (`termux_scheduler.rs`) and
  stay as they are. Moving that decision into `vulcan sync run` is a later step.
- **The n8n workflow** that forwards webhooks to Telegram (Eric's). Once titles carry the
  machine, its own "(machine)" suffix and footer are redundant.
- **Hub delivery** (`@owner` posts), which has its own attention model (hub-attention.md).

## 11. Tests

- **Classification:** each row of §3 from a constructed outcome. None reads message text.
- **Silence:**
  - `HeadMoved` then success, a lost push race then success, and the five-minute `pictures`
    sequence send nothing;
  - a restart with retained attention jobs and no `problems.json` sends nothing.
- **Persistence:** a busy problem lasting 20 minutes and 3 cycles sends one notice, then one
  fixed notice with its duration. One lasting 20 minutes and a single cycle sends none until a
  second cycle fails.
- **Coexisting:**
  - a mirror problem with succeeding jobs stays open, with no flapping;
  - it is fixed when the mirror is current or removed.
- **Restarts:**
  - an open, notified problem stays notified across a simulated restart;
  - its reminder comes 24 hours after its notice, not after the restart;
  - a still-paused branch does not re-notify.
- **Ledger:**
  - a job that fixes one problem and opens another delivers both;
  - idempotency keys are per notice;
  - after a simulated rollback, the old ledger file still loads and delivers;
  - a crash between the ledger write and `notified` re-enqueues the notice once;
  - a problem fixed while a sink was down retires its undelivered opening for that sink.
- **Wording:**
  - no rendered text contains a reason code, bracketed category or job ID;
  - each recognized cause is snapshot-tested;
  - narrowing for a Telegram user never alters a fix line.
- **Config:**
  - `transient_minutes` default and override;
  - `reminders = false`;
  - the network keys keep their meaning.

## 12. Documents to update with the implementation

- `daemon-runtime.md` (the notices paragraph);
- `none-mode.md` (the mirror alert);
- `docs/guide/git-sync.md` (notifications);
- the `sync-workflow` skill (its notices section, with a version bump);
- `docs/reference/config.md` (the new keys);
- `daemon config set-notifications` flags for `transient_minutes` and `reminders`;
- the declarative device config (`daemon plan|apply`, `managed_by`) fields;
- `daemon alert-status` output.

## 13. Implementation notes

- `vulcan-daemon/src/problems.rs` holds the tracker, `notice_text.rs` the words, and
  `alert_delivery.rs` the notices ledger. The executors and the delivery worker share one tracker.
- A pause that an older daemon retained without its typed fields is the cause `paused`
  (`persisting`), since its reason cannot be read without parsing text.
- `mirror-config:<name>` notices use the event `sync_mirror_behind`, the mirror event §7 names.
- Every notice carries `duration_seconds` (how long the problem has lasted so far), not only fixed
  ones; the body's "For 20 min" uses it.
- A reminder's title keeps the few words: `<wiki> on <machine>: branch needs you, still stuck (3 days)`.
- The fixed notice of a problem seeded at startup, or opened by a record an older daemon wrote, goes
  to every sync sink, since no record says which sinks received the opening.
- The problems one notice opened (a grouped network outage) are reminded in one notice; every
  other problem is reminded on its own. A reminder retires, on the sinks it goes to, the older
  notices of its problems that those sinks have not received.
- A notice that speaks for several wikis is retired, by a reminder or a fixed notice, only once
  every wiki it names is settled (`settled_wikis` on its ledger record).
- `vulcan sync status` lists open problems in its human output, and its JSON adds them as an
  optional `problems` array.
- ntfy sequence ids replace the `:` of a notice id with `_`.
- With no sink configured, or with sinks of which none takes sync events, a notice is only
  logged, and counts as given so it is logged once. So does a fixed notice when no sink received
  the opening.
- A fixed notice says the job state `succeeded`, whatever state the job that resolved the problem
  ended in. Loading the notices ledger drops a record that fails validation, with a warning,
  instead of refusing the whole file.
- A fixed notice the ledger fails to record is not lost: the resolved problem waits in the
  `fixed` list of `problems.json`, keeping its opening protected, and the notice is offered again
  a minute later until the ledger takes it.
- Evidence against a cause (§4): a job with a report (it ran its whole cycle) resolves `network`
  and breaks the streak of every `persisting` cause it does not show, and a network failure,
  which comes after capture, breaks a `capture-busy` streak. An unnotified problem is then
  dropped; a notified one stays open with its streak reset, until sync works again. Failures
  that alternate without a report (busy and repository) keep their streaks and surface.
- `branch-paused` and `branch-deferred` resolve only on a lane that did its work: up to date,
  fast-forwarded, merged, rebased, adopted, or skipped (nothing to pull). A failed lane says
  nothing, and a pause and a deferral never resolve each other.
- Problems seeded from retained jobs count as notified only when they are `needs-you`; seeded
  `persisting` problems open at load, unnotified.
- `mirror-config:<name>` uses the branch lane's check (made against the branch's real upstream)
  when the lane ran, else the daemon's own check; a remote is missing only when Git lists the
  remotes without it, and the problem notifies after two cycles. A `mirror:<name>` problem
  resolves when `mirror-config:<name>` appears for the same name.
- `mirror:<name>` notices carry `mirror_outcome`; a `rejected` mirror (commits or a tag of its own)
  reads "has commits or tags of its own" and is told to be reconciled by hand. The problem stays
  open until every part the mirror receives (the branch, and with `sync.mirror_device_backup` and
  `sync.mirror_tags` the device backup and the tags) is current.
- The fixed notice of a problem that never stopped sync (a mirror, a mirror configuration, a
  shared identity) reads "<what>, resolved (after …)" instead of "syncing again".
- With `network_mode = "ignore"`, network problems are not reminded, and startup retires
  undelivered network reminders with the other network notices.
- `problems.json` is written only when the problems changed.
