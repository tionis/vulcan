# Mutation coordination and lock audit

This document records the Phase 10.7.4 lock audit. It is both the migration baseline and the
contract for hosted execution. An in-process scheduler may reduce contention, but filesystem locks
remain authoritative because direct CLI commands and multiple processes must remain safe.

## Canonical identities

- A vault lock is identified by the canonical materialized vault root and stored at
  `<vault>/.vulcan/write.lock`, with a writer-preference turnstile at `<vault>/.vulcan/write.intent`:
  writers hold the intent lock exclusively around the vault lock, and readers pass through it shared
  before taking the shared vault lock, so overlapping readers cannot starve a writer. A thread that
  already holds the shared vault lock and asks for it again shares the lock it holds instead of
  passing the turnstile once more, where a waiting writer would make it wait for its own lock (an
  MCP request gate holding the lock around a read that takes it again deadlocked against an index
  watcher's scan this way); the lock is released with its last guard. Callers must
  canonicalize before constructing `VaultPaths`; two path
  aliases must not produce two lock identities. Both lock files are device-local coordination state,
  excluded from sync snapshots and worktree-equivalence checks, and acquiring it does not scaffold
  unrelated `.vulcan` files that could invalidate a prepared frontier.
- A repository lock is identified by the canonical Git directory returned by repository discovery
  and stored at `<git-dir>/vulcan-sync/sync.lock`. Linked worktrees that share Git metadata therefore
  share the repository mutation boundary even when their materialized roots differ.
- A durable registration ID is routing metadata, not a substitute for either filesystem identity.
  Re-registering or aliasing a path must not create a second lock domain.

`vulcan_app::execution::ExecutionVaultIdentity` and `ExecutionRepositoryIdentity` carry these
resolved identities into hosted dispatch.

## Required ordering

Every operation that needs more than one lock uses this order:

1. resolve canonical vault and repository identity without holding a mutation lock;
2. enter the bounded in-process vault/repository scheduler;
3. acquire the vault application-write lock;
4. acquire the repository mutation lock if Git metadata or the worktree is involved;
5. open short-lived SQLite/cache write transactions only while needed;
6. release in reverse order.

Preparation that may block on a network, credential helper, model, or human review occurs before
step 2 where possible. The apply phase reacquires the scheduler/filesystem locks and revalidates the
current permission grant, configuration revision, source hashes or Git frontier, and durable
operation identity. Existing sync transaction scope is not narrowed merely to increase throughput.

Finite sync is the one holder that releases and reacquires the vault lock while it keeps the
repository lock. Fetches and pushes change only Git objects and refs, which vault writers never
touch, and a remote that hangs until ssh times out would otherwise block every vault write for the
length of each attempt. The sync therefore leaves the vault lock for each remote round trip and
waits for it again before it reads or changes the work tree; the repository lock it keeps excludes
auto-commit and other Vulcan Git writers, so the branch cannot move meanwhile. That reacquisition
inverts the ordering above, which cannot deadlock because every vault-lock holder that then needs
the repository lock waits for it only boundedly: a second sync steps out of the vault lock and
retries until the first ends, and other workflows fail with the repository-lock error after the
bounded wait.

## Inventory

| Surface | Current cross-process boundary | Scope and contention | Hosted requirement |
| --- | --- | --- | --- |
| Core/app note, property, Bases, refactor, import, maintenance, vector, and scan writes | `vulcan_core::write_lock` | Exclusive/shared advisory lock at `.vulcan/write.lock`; acquisition currently waits in the OS | Use canonical vault identity and enter the scheduler first; retain the same file lock |
| mdbase managed writes | Vault write lock plus durable mdbase journal | Plan/apply revalidates revisions while holding the vault lock; cooperative reads use the shared side | Preserve journal and stale-plan checks; do not treat queue admission as authorization |
| Finite sync | Vault write lock outside `vulcan_sync::RepositoryLock` for initialized vaults | Repository lock across capture, fetch, branch pull, and push; the vault lock across capture and branch pull, released for each fetch and push (see above); a second sync waiting for the repository leaves the vault lock between tries; uninitialized plain Git vaults have no `.vulcan` application lock yet | Retain the full repository transaction scope and take the vault lock first on entry |
| Branch replay apply (conflict worker) | Vault write lock outside the repository lock when `.vulcan/` exists | Serializes the two-way checkout and the compare-and-swap of the branch ref; preparation holds neither lock | Retain the lease and refuse-to-overwrite checks |
| Devices, legacy conflict archive, advertisements | Repository lock | Serializes metadata/ref changes that do not apply a new tree to the materialized vault | Share the repository scheduler/lock across worktrees using the same Git directory |
| CLI/MCP auto-commit and explicit Git commit | Vulcan repository lock outside Git's index/ref locks | Runs after the originating vault mutation lock has normally been released; serializes with finite sync and other Vulcan Git writers | Enter the repository scheduler and revalidate the candidate path set after acquisition |
| Daemon batched auto-commit | Host mutation gate for the vault and repository, then the Vulcan repository lock | Plans (including any agent call) without locks, then rereads the candidate set under the lock and commits only if it is unchanged; otherwise regroups deterministically once | Same as CLI auto-commit; a changed work tree or `HEAD` is reported rather than committed |
| Daemon sync and conflict workers | Existing `SyncSupervisor` coalescing plus the same app/repository locks | Supervisor serializes its own sync jobs but is not a general mutation lock | Keep supervisor semantics; all hosted writers additionally use the shared scheduler |
| HTTP, MCP, companion, and future REST adapters | Workflow-dependent app locks | Transport does not itself establish a new lock identity | Construct one execution context and dispatch through the same scheduler/workflow as direct mode |
| SQLite/cache transactions | SQLite locking and, for rebuild/update workflows, vault write lock | Cache is rebuildable and transactions should be short | Always innermost; never wait for network, repository, or scheduler work while a transaction is open |
| Outline publication/pull and integration state | Connector-specific state lock; pull also uses the vault lock | Remote preparation is bounded; local apply is journaled and stale checked | Keep remote preparation outside mutation locks and revalidate the local/remote plan at apply |

## Audit findings carried into implementation

The audit identified three coordination gaps. Finite sync, conflict application, and core
Git/auto-commit entrypoints now use the ordered cross-process locks; hosted adapters resolve
canonical identity before entering the scheduler:

1. ordinary vault writes and finite sync formerly used different cross-process locks, allowing a
   direct write to overlap a sync worktree transaction;
2. auto-commit and explicit Git commit formerly relied only on Git's low-level locks and did not
   participate in the Vulcan repository mutation lock;
3. `VaultPaths::new` does not canonicalize by itself, so adapters resolve identity before lock
   acquisition rather than assuming spelling-equivalent paths coordinate.

These are not reasons to weaken existing locks. The shared mutation guard and hosted scheduler must
bridge the lock domains in the required order, and direct entrypoints must retain equivalent
cross-process protection.

Ordinary Markdown fallbacks for MCP-facing task create, complete, and reschedule now reuse the
stale-checked note write lock after managed-mdbase routing. This covers the same direct CLI calls;
multi-file conversion and archive moves are journaled as described below, and other task side
effects still require a separate coordinated transaction audit.
Single-note TaskNotes conversion also uses that lock and rejects a source changed after planning.
When either line-to-note conversion endpoint is an mdbase record, the ordinary source and managed
target share one validated journal batch. Since 2026-12-25 a purely ordinary line-to-note
conversion and an ordinary TaskNotes archive move (the task at its archive path, its removed
source, and every note whose links into the task change) are each one change on the rewrite
journal, the one moves and refactors use: under the vault lock, a note edited or a target created
since planning refuses the change with nothing written (`rewrite_stale`), a failed write restores
what was written (`rewrite_rolled_back`), and a crash part-way is rolled back by the next scan,
task mutation, refactor, or named MCP startup. Rollback restores a file only while it still holds
the bytes the change wrote. An archive move records the source and destination as a rename hint,
so the task keeps its document identity. Task mutations roll back an interrupted change before
planning; a pending ordinary write batch left by an older Vulcan is still finished by unguarded
task commands and scans, and refused by guarded ones.
Ordinary TaskNotes add uses the same lock and exclusive create to reject a late destination collision.
Task metadata updates to ordinary notes, including pomodoro state stored in daily notes, check the
original source bytes under that lock; creating a missing periodic note refuses a late collision.

MCP `task_create`, `task_complete`, and `task_reschedule` now pass their attenuated connection
guard into the app apply call. The app checks the actual resolved target before managed routing
or the ordinary write, rather than relying only on the MCP adapter's earlier dry-run path
preview. Completion and rescheduling check both TaskNotes and inline-task branches.

For profile-scoped note creation, explicit templates and creation triggers carry the same path
grant into Templater's native and JS file-create/move callbacks. A file create must be writable;
a move checks source and destination authority, then dry-runs backlink rewrites and checks every
rewritten path before applying under one vault write lock. A template that redirects the final
note path must also have write authority there. Templater file creation shares the ordinary-note
write lock, collision refusal, and managed-collection guard. These checks prevent template side
effects from escaping an MCP connection grant. The direct creation-trigger entrypoint now
stale-checks its final target under the ordinary-note lock after rendering and plugin hooks,
including when a template moved the target. Rendering several effects is not yet one atomic,
stale-checked transaction; the remaining template write-path audit is still open.

Direct `template create` and `template insert` now use that same ordinary-note final-write
boundary: create refuses a destination created after rendering, and insert rejects a target
changed since it was read. This does not make earlier Templater side effects atomic with the
final note write.

The ordinary-write core now supports rename-aware batches as a foundation for that template
transaction. A version-2 journal includes validated destination-to-source hints whose endpoints
must be a unique create/delete pair in the recorded changes. Publication and recovery finish a
rename-aware cache scan under the same vault lock before removing the journal. This preserves
document identity even when the moved note's final content differs, including a retry after the
cache committed but journal removal did not. Version-1 journals retain their original digest
encoding and recovery behavior. Direct template insertion and creation triggers on existing
ordinary notes now stage native/JS moves, renames, backlink rewrites, and companion creates with
the final note update through that API. Rendering uses the staged file view; locked publication
rechecks preimages, managed-path classification, and current write/refactor/read authority.
Repeated moves collapse to the final destination. New-note creation refuses moving an existing
note at its requested path. Generic standalone rendering and plugin/system-command effects remain
outside this transaction; ordinary batches still have their explicit 32-path bound.

## Hosted scheduler

`vulcan_daemon::mutation_scheduler::MutationScheduler` is the process-wide admission layer owned by
`HostSupervisor`. It has fixed bounds for queued operations, total in-flight operations, and reads
per vault. A vault `RwLock` permits bounded concurrent reads but excludes mutations; canonical
repository keys add a shared mutation lane across distinct worktrees/vault registrations that use
the same Git metadata. Different vaults without a shared repository lane continue independently.

Admission checks cancellation/deadline while waiting. Once the vault and optional repository lanes
are held, the adapter-provided revalidation callback runs before dispatch, so queued permission or
configuration changes fail closed. A returned permit represents only in-process admission; the
workflow must still acquire the filesystem locks listed above in the same order.

## Contention and failure semantics

- Scheduler queue admission is bounded and deadline-aware. Rejection before dispatch is known not
  to have mutated state.
- A filesystem-lock contention error is retryable only when the operation has not begun mutation.
- Cancellation is cooperative. Once synchronous apply has started, response timeout, caller
  disconnect, or dropped async task does not prove the write stopped.
- A write whose completion cannot be established is reported as indeterminate. Clients query the
  durable operation/job status or use the workflow's journal recovery; they never silently retry it
  through direct mode.
- No in-memory queue provides exactly-once execution. Recoverable operations use durable identities
  and journals outside `cache.db`; other mutations use stale-input/idempotency checks where their
  contract provides them.

## Hosted execution and durable job projections

Real daemon hosts own one `HostedExecutor` backed by the process-wide scheduler and a job ledger at
`<state-root>/daemon/hosted-jobs/`. This is device-global operational state, not per-vault
configuration and not rebuildable cache data. Ephemeral supervisor instances used by unit tests do
not invent a persistence location. File-tree synchronization continues to use `SyncSupervisor` and
its journals; the generic ledger does not replace sync coalescing, aggregate status, or replay.

Every hosted operation receives its durable ULID before queue admission. Its record progresses from
`queued` to `running` and then to `succeeded` or `failed`; a response deadline or cancellation after
dispatch temporarily records `indeterminate` while a detached monitor continues waiting for the
blocking operation. Status and cancellation use the same operation identity. Records include the
request/service identities, canonical vault and repository identities, dispatch and commit
knowledge, retry class, and a bounded diagnostic. They are atomically persisted in owner-only files
and surviving non-terminal records become `interrupted` during restart recovery. Startup never
replays them.

The hosted ledger retains known terminal outcomes for 30 days and terminal records whose commit
outcome is unknown for 90 days. A bounded sweep on startup and after batches of registrations
removes only validated, expired terminal records. Each instance admits at most 16,384 retained
records; when all capacity is occupied by fresh or active records, registration fails before
dispatch rather than evicting an operation whose status a caller may still need. Status lookup may
return not-found after its retention horizon, so an old unknown write requires vault inspection.

The retry projection is deliberately conservative:

- work rejected while still queued has `dispatched = false` and can be status-checked before a new
  request;
- read-only/idempotent work can be status-checked and retried only under that operation contract;
- workflows with their own durable journal resume through that recovery mechanism;
- a non-idempotent operation dispatched without a conclusive commit result is never retried
  directly.

`spawn_blocking` owns the in-process permit for the whole synchronous operation. Dropping the caller
future, reaching its deadline, or setting its cancellation token does not abort that thread. The
workflow observes cancellation at explicit checkpoints; meanwhile the monitor persists its eventual
result even after the original response has returned an unknown-outcome error.

The acceptance suite exercises the boundaries rather than only the scheduler in isolation: a
hosted mutation waits behind a direct CLI vault lock, sync's repository lock excludes auto-commit
and reviewed conflict application, stale conflict plans remain rejected, queued permission changes
fail revalidation, independent vaults progress concurrently, a timed-out committed write is applied
once and later reports success, and restart recovery classifies unfinished identities without
replaying them.
