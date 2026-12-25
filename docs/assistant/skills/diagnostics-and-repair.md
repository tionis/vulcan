---
name: diagnostics-and-repair
description: Diagnose vault health, broken links, parser diagnostics, suspicious state, synchronization pauses or conflicts, and repairable problems. Use when the user asks why something is broken, wants a health check, sees diagnostics, or needs safe repair steps before editing notes.
version: 39
tools:
  - doctor
  - cache_verify
  - repair
  - search
  - graph
  - help
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Diagnostics and Repair

## When to Use This Skill

Use this skill for investigation before mutation: broken links, malformed frontmatter, stale cache,
diagnostics, orphaned assets, search mismatches, and unexpected graph/query results.

## Recommended Flow

1. Run a read-only diagnostic command first: `doctor`, `cache verify`, `search --explain`, or graph diagnostics. `doctor`'s `sync_conflict_copies` lists conflict copies a file synchronizer such as Syncthing left (`Note.sync-conflict-<date>-<time>-<device>.md`); merge each into its original and delete it rather than editing the copy. Its `plugin_settings` lists calendar risks in `.obsidian/plugins/*/data.json`: a CalDAV password or account token stored in plain text in synced settings, and one collection's tasks (VTODO) written by several tools. Report them to the user; never copy, print, or move the credential yourself. Its `navigation` section lists generated folder-note navigation (Waypoint/Landmark regions) that is stale, an unexpanded trigger, malformed (orphan, nested, or duplicate markers), or outside a valid folder note, including folder notes a move outside Vulcan invalidated; `vulcan navigation reconcile --dry-run` shows the fix for stale ones, malformed markers need a deliberate edit. Its `config` section lists Vulcan configuration that did not apply: a file that does not parse, or keys that were ignored, often because a newer Vulcan on another device wrote them; updating this device's Vulcan is then the fix, not deleting the key.
2. Classify the problem as source-note content, derived cache/index state, config/permission state, or unsupported syntax.
3. Use dry-run repair/fix modes when available.
4. Only patch source notes after identifying the smallest concrete fix.
5. When a sync failure notification arrived, start with `vulcan sync failures [<wiki>]` (or `--job <id>` from the notification): it shows the full error text the notice summarized, newest first, even after a daemon restart. For Git-backed device sync, run `vulcan sync doctor [<wiki>]` before mutation, then `vulcan sync status` for the proposed finite cycle. Doctor distinguishes unavailable Git, unsupported layout, unreadable or divergent refs, offline remotes, active locks, retained journals, missing ignore rules, filter/LFS requirements, cache drift, and target-platform incompatibilities. A registered wiki uses its stored profile and platform; an unregistered files-only path needs `sync doctor --profile files-only`. Vulcan's lock cannot exclude external Git processes; do not switch branches or run external Git during an unattended job. A registered wiki uses its recorded platform profile even when doctor runs on another host. Case-fold, canonical-Unicode, and Windows-reserved-name errors mean the tree cannot be represented safely; executable-bit, link-file symlink, and long-path warnings require target-device review. A paused status identifies in-progress Git state,
  unexpected HEAD movement, or a branch sync could not integrate (`branch_paused`); local commits and the device snapshot are kept. Sync carries only commits, so "my edit did not sync" usually means the edit was never committed.
6. For missing background updates, run `vulcan daemon status`. It authenticates a live loopback capability request and reports the runtime address, PID, uptime, registrations, each wiki's durable cache freshness/generation/last scan error, and every hosted service, including the required companion listener and disabled or degraded workers. `dirty` means a scan is pending; `fresh` means a completed scan observed canonical files, not that filesystem event delivery is authoritative; `following` means another Vulcan process (an editor, `vulcan serve`, or MCP over HTTP) owns the vault's index through `.vulcan/index-owner.lock` and the daemon follows its scans until it exits. Inspect each service's lifecycle state, start/restart counts, and sanitized last failure before restarting; an exhausted optional worker stays visible as failed while an unexpected required-worker or listener exit requests daemon shutdown. A stale runtime record is reported as stopped. Review `vulcan daemon install --dry-run` and refresh the native service after moving or upgrading the executable. Restart with `vulcan daemon start --detach` only after confirming no service is live. `vulcan daemon stop`, Ctrl-C, and graceful service-manager termination stop new companion ingress before queuing a final retained `shutdown` sync for every active Git-backed wiki, wait up to 30 seconds, and cooperatively cancel unfinished work before stopping; paused and non-Git registrations remain excluded. A detected suspend gap queues a `resume` sync after wake. A forced kill, abrupt power loss, offline remote, or OS termination without a grace period cannot guarantee publication. Direct `vulcan sync run` remains a valid diagnostic and recovery path without the daemon.
   Remote changes arrive through adaptive polling: an idle wiki may wait up to
   `sync.poll_max_seconds` (default 900) before its next check. Run `vulcan sync run <wiki>` to
   check at once, or lower the maximum for that wiki.
7. For unattended-resolution problems, run `vulcan --output json daemon conflict-status`. A missing
   first pass requires checking daemon status, non-secret daemon config, the provider-key
   environment, and whether configuration was reloaded. `waiting for error backoff` is a
   durable five-minute delay; use `error` and `retry_after_unix_ms` to repair the cause and determine
   when to retry rather than restarting repeatedly. `declined_replay` means the paused branch needs
   a person's `git pull --rebase`, not that state is lost.
8. Inspect `state.recovered_from` and `state.retained` in JSON sync output. The retained phase and captured object IDs distinguish an offline/cancelled cycle from an uncaptured failure. Recovery journals are authoritative device-local operational state outside `.vulcan/cache.db`; do not remove them as a cache repair.
9. `vulcan sync doctor` reports whether a stable device identity already exists but never creates one. Missing identity before the first mutating sync is informational; malformed or unsupported identity state is an error requiring preservation and review.
10. Treat `state.apply-marker` as an interrupted transaction left by an older version, not cache damage. Preserve the private-Git-directory marker and device-local journal, avoid manual ref cleanup, and rerun sync.
11. A mutating sync applies the same target-platform preflight as doctor. If a local tree is incompatible, its bytes and object ID are already captured and the journal remains at `captured`; no remote query occurred. Fix or rename the reported paths on a platform that can represent them, then rerun sync rather than bypassing the profile.
12. In detached Git-loss reports, `possibly_lost_hidden_ref_namespaces` is the complete version-2 local recovery inventory plus legacy development roots. The materialized vault can be recaptured, but unpushed candidates, old epochs, conflicts, checkpoints, proposals, or recovery objects that existed only in the deleted private Git directory cannot be reconstructed. `refs.namespace_version` identifies the ref contract used by ordinary sync reports.
13. If `git.filters` is an error, inspect the typed `required_filters` entries. Every declared driver needs either `process_configured: true` or both `clean_configured` and `smudge_configured`; an LFS driver also needs `executable_available: true`. Install/configure the same round-trip driver used by ordinary Git before retrying. Sync deliberately stops before capture and remote access rather than committing unfiltered bytes.
14. For a manually installed portable binary, use `vulcan self-update check` before `vulcan self-update apply --dry-run`. Signature verification and newer-version checks are safety boundaries; do not add `--allow-unsigned` or `--allow-downgrade` unless the user explicitly accepts that narrower trust or rollback decision. Current builds verify stable metadata with the stable-only, hardware-held `stable-2026-10` identity. Binaries older than 0.3.0 trust only the retired `stable-2026-09` key, so once stable releases are signed only with `stable-2026-10` they need one manually checksummed archive/package installation to acquire the current trust and must not treat an unsigned override as the ongoing stable path. The rolling development stream additionally requires `--channel main` and verifies the independent `main-2026-09` identity. A "carries no signatures yet" error means the descriptor was served unsigned, typically while a just-published build awaits signing or GitHub's download path catches up; retry after a few minutes, and if it persists inspect the separate hosted signing workflow. A "not signed by a trusted key" error instead usually means the binary predates the channel's current key; no workstation daemon or timer is part of the release path. Never run `self-update` for an APT, Homebrew, WinGet, or other package-managed installation; use its package manager, then refresh and restart the daemon service if needed.
15. For a portable installation that should update unattended, preview `vulcan self-update schedule install --at 03:00 --notify-on-failure --dry-run`, then install it and inspect the retained configuration with `vulcan self-update schedule show`. Linux uses a user timer, macOS a LaunchAgent, and Windows a current-user scheduled task; Android/Termux uses the approximate `--android-period-hours` interval because JobScheduler does not promise an exact wall-clock time. New unattended schedules default to unmetered network and battery-not-low; `--network any`, `--allow-low-battery`, `--require-charging`, and `--defer-on-unknown` make the saved policy explicit. Termux projects network, battery, and charging settings into JobScheduler; the runtime also reports a `deferred` reason and observed conditions when a known restriction prevents work. Unknown readings are allowed by default so an unsupported host probe cannot starve updates indefinitely. Linux probes NetworkManager and system battery data; macOS and Windows probe battery data. Metered state currently remains unknown on macOS and Windows when no native probe is available. The stable channel remains the default; `--channel main` is an explicit rolling-stream choice, and unattended schedules reject `--allow-unsigned`. The scheduled `self-update run` cycle verifies and downloads before stopping a daemon, rejects unresponsive runtime state, requests the ordinary final-sync shutdown, and restores the installed daemon service or detached process after replacement. Use `vulcan self-update schedule uninstall --dry-run` before removing only the scheduler projection.

## Guardrails

- For a blocked ordinary TaskNotes conversion or archive, run `vulcan --output json repair ordinary-write status` with a full-vault read/write profile and inspect every listed path. A `recoverable: true` batch can use `repair ordinary-write roll-forward --dry-run` followed by `roll-forward`. For a diverged batch, manually reconcile both paths, then use `repair ordinary-write accept-current <transaction-id> --review-token <review-token> --dry-run` (a dry run needs no `--confirm`) and rerun with `--confirm` instead of `--dry-run` only after review. The review token is bound to observed file bytes; stale reviews are rejected. Accepting current files retires the pending plan without changing note bytes and refreshes the index. Never delete the journal as a cache repair.
- When an mdbase read or write reports `recovery_required` or `recovery_blocked`, run `vulcan --output json repair mdbase-write status` under a profile that can read and write every affected record (other profiles get a generic denial). `recovery` says whether recovery rolls back, rolls forward, or finishes; when `recoverable` is true, run `repair mdbase-write recover --dry-run`, then `recover`, which refreshes the record cache and index. For a `blocked` transaction, reconcile every `diverged` path by hand, then `repair mdbase-write accept-current <transaction-id> --review-token <review-token> --dry-run`, and rerun with `--confirm` instead of `--dry-run` after review; current files are kept and the journal is retired as evidence. Never delete the journal.
- A full, incremental, or watcher scan recovers an ordinary-write batch before indexing. If scan reports externally changed ordinary-write bytes, the cache has not indexed that partial transaction; inspect and reconcile the journal before rerunning scan. A watcher event for only one path may rescan the whole vault after recovery so the other journal paths are reflected too.
- Editor diagnostics from `vulcan lsp` cover open buffers including unsaved text, with the same codes as `doctor` (`unresolved-link`, `ambiguous-link`, `outside-vault-link`, `missing-heading`, `missing-block`, `malformed-subpath`, `malformed-frontmatter`). `doctor` reads saved files only; its link and parse issues carry a 1-based `line`. A link that resolves in the editor but not in `doctor` usually points at a note that exists only as an unsaved buffer; save it rather than "fixing" the link.
- `doctor`'s `broken_subpaths` lists links that reach their note but not the heading or block they name (`missing-heading`, `missing-block`) or whose subpath cannot name anything (`malformed-subpath`). Headings match as in Obsidian: case-insensitive, punctuation read as a space (`[[Note#Part one]]` finds `# Part: one`), nested `#Parent#Child` within the parent's section; Markdown links may also use GitHub-style slugs. Each link issue carries `byte_range`, `raw_text`, and `suggestions` (`create-note`, `choose-target`, `rewrite-subpath` to the closest existing heading, `remove-subpath`). Suggestions are proposals, never applied: confirm a `rewrite-subpath` guess with the user or the target's outline, then apply it with `note patch` on the exact `raw_text`, or rename the heading back with `refactor rename-heading` when the target heading was renamed by mistake.
- `doctor`'s `broken_canvas_refs` lists JSON Canvas file nodes and group backgrounds naming a vault file that does not exist (code `broken-canvas-ref`; they are not repeated under `unresolved_links` and not checked for headings); an invalid canvas shows under `parse_failures` as `Invalid canvas: …`. Inspect one with `vulcan canvas refs <canvas>` or `vulcan canvas validate <canvas>`. Moving or renaming the target with `vulcan refactor move` rewrites canvas references; hand-editing canvas JSON is rarely needed.
- An Excalidraw drawing (`.excalidraw`, or a `.excalidraw.md` note) whose scene cannot be read shows under `parse_failures` as `Invalid Excalidraw drawing: …` (a missing `## Drawing` block, a compressed-json block that does not decompress, or invalid scene JSON). Its element links and embedded images are ordinary links, so a missing target is an unresolved link like any other. Repair drawings in Obsidian's Excalidraw plugin rather than by hand; a compressed block is not editable text.
- Do not "fix" diagnostics by deleting content unless the user explicitly wants deletion.
- Parser unsupported-syntax diagnostics are not always data loss; preserve source where possible.
- Cache/index repair should not edit notes.
- For bulk repairs, inspect changed paths and commit separately from unrelated edits.
- Do not weaken update signature or version policy to make a failed update check pass. Confirm the
  installation owner, selected channel, target, current version, and configured project key first.
- Do not install Vulcan's unattended self-update schedule over a package-managed binary. Use the
  package manager's supported timer or automatic-upgrade mechanism so ownership remains singular.
- Do not clear staged state or rewrite Vulcan-owned refs merely to make synchronization
  continue. Sync never changes the index; a staged change in a file the incoming commits touch
  only defers the pull.
- Do not remove sync journals or apply markers as a repair shortcut. They are durable evidence of an interrupted transaction.
- Conflict records retained from the removed whole-worktree mode stay readable through `vulcan sync conflicts` and `vulcan sync conflicts <id>` (per-side object IDs, modes, hashes, byte counts) and archivable, but can no longer be resolved. Their commits remain Git-reachable behind Vulcan refs, so cache repair and note cleanup must never delete them; recover wanted bytes with ordinary Git and commit them.
- List-level paths are a bounded preview. If `paths_complete` is false, use detail pagination before drawing conclusions about affected files.
- A `formatting_candidate` classification can help prioritize a formatter storm, but it is not proof of semantic equivalence and never changes the required review action.
- When the record is large, add `--path-offset <n> --path-limit <1-256>` and follow the explicit `next_offset`; use global progress totals to distinguish pending, in-flight, applied, and rebase-required groups. When `groups_complete` is false, group detail is scoped to the returned page. Do not diagnose absent paths from a single page.
- Path pages are bounded by both record count and serialized bytes. A path-count, page-size, or diagnostics-limit error means immutable evidence could not be safely represented; preserve the Git refs and address the pathological metadata instead of enlarging state files manually.

## Example Moves

- Explain why a wikilink is unresolved and propose the safest rename/move/link fix.
- Distinguish malformed frontmatter from a cache migration issue.
- Run doctor, apply a targeted repair, then re-run diagnostics to verify.

## Device-key enrollment hints

`vulcan sync doctor` reports `sync.transport`. An `info` line saying the vault "is not enrolled with the
device key" is a hint, not a fault: the transport policy defaults to `device-key`, so run
`vulcan vault enroll <wiki>` to set it up, or `vulcan device config set-transport ambient` if the user
wants to keep their own SSH setup. A `stale` value means the `vulcan` executable named by the
repository's `core.sshCommand` is gone: plain `git` quietly falls back to ordinary `ssh`, and re-running
`vulcan sync transport bind` repairs it. An `error` that the bound device key cannot authenticate means
the remote no longer accepts it (for example after a revocation); Vulcan never unbinds for the user, so
explain the options (`vulcan vault enroll <wiki>` after the key is authorized again, or
`vulcan sync transport unbind`) and let them choose. If the diagnostic says this process uses a
different device than the installation's bound one (for example only the daemon fails), the process
reads the wrong identity directory: check its `HOME`/`XDG_DATA_HOME` and never re-bind, which would
lock the installation key out. Re-bind only when the diagnostic says the key itself changed.

