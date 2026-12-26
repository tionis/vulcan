# Ready roadmap packages

Triage of every open box in `docs/ROADMAP.md` on 2026-12-25. Each section with open boxes carries a
**Triage 2026-12-25** note saying whether its boxes are done, superseded, on hold (with the decision
or blocker), candidate (needs the promotion gate in "Delivery horizons and phase gates"), or ready.
Boxes found done were ticked with evidence; superseded boxes were marked `[-]` with what replaced them.

The packages below need no decision from Eric: their prerequisites are in place and their scope is
settled in the roadmap or a spec. Ranked by value and readiness. Sizes: S (one short session),
M (one session), L (several sessions; split as noted). Work in progress elsewhere on 2026-12-25 is
excluded: wiki-shell slice 5 (13.0a), trusted-commit integration routes (10.8), journal follow-ups,
and timing tests.

Counts at triage time: 796 open boxes, of which about 60 were done or superseded, about 160 are
ready (60 of them Phase 19 Gates A–B, see "Needs a go-ahead"), and the rest are on hold or candidates.

## Ranked packages

### R1. Web app milestone 2: note management and inbox capture (M)

**Done (2026-12-25):** see ROADMAP 14.2.

Write routes in `vulcan_app::web_api` and the daemon adapter, each with a UI: create a note (with a
template choice), move or rename with the link-rewrite dry-run as a preview, delete with a
broken-link impact preview, and inbox capture. Every route is filtered by the signed-in person's
profile write paths and supports dry run. This is the first write slice of the app and sets up the
write API and its authority tests that R2 and R3 reuse. Boxes: 14.2 (all four). Risks: write
authority (profile write paths, the remote's ceiling) needs tests through the HTTP driver; the web
app is also being changed by the wiki-shell slices, so keep changes to new views and routes.

### R2. Web app milestone 2: co-editing core (L, split server and client)

Per `docs/specs/web-app.md` §6: `yrs` in the daemon behind `WS <endpoint>/app/collab?vault=&path=`
with the y-websocket sync and awareness protocol; one Yjs document per open note as a
`LiveDocument`, claimed in `integrations::sessions` so a HedgeDoc share and the app exclude each
other; flush through the ordinary note-write workflow after a quiet period and on last disconnect;
outside writes merged in through `LiveText`; crash recovery as a device-local update log. Client: a
CodeMirror 6 editor with y-codemirror and presence that keeps editing through disconnects. Boxes:
14.1 editor component and crash recovery; 16.5 collab endpoint, per-note documents, sync protocol,
presence, materialization, graceful degradation. Risks: the largest package; worth an adversarial
design review first; pin Yjs and CodeMirror versions; better after R1 has the write authority.

**Design reviewed (2026-12-25):** [`docs/design/web-coediting.md`](design/web-coediting.md), with
two adversarial reviews and all 32 findings resolved there (§15); five open questions for Eric
(§16) have default answers the steps below follow. The design replaces y-websocket with a small
Vulcan provider over `y-protocols` and pins `yrs` 0.28.2, Yjs 13.6.33, y-codemirror.next 0.3.6 and
CodeMirror 6 (§3). Steps, each mergeable on its own with its tests:

**Progress (2026-12-25):** step 1 is implemented in `vulcan-app::collab` (no boxes ticked; it
closes none). Two findings changed the design in detail, recorded in its §18: server diffs and
merges are line-aware instead of `hedgesync_core::diff` (the property test found the character diff
losing text under a concurrent delete), and the provider must hold local updates until it answered
the server's sync step 1. Step 2 (the update log and crash recovery) is implemented too and ticks
14.1's session persistence; the property test with restarts found recovery re-resolving a flush
intent it had settled only in memory, and the intent resolution was changed so a stale flush cut off
before its outcome cannot drop text (design §18). Step 3 (the daemon transport) is implemented
too and ticks 16.5's endpoint, per-note documents, sync protocol, presence and materialization: the
actor threads went to `vulcan-app::collab::service` rather than the daemon crate, the open
question Q5 numbers became `[web] collab_*` keys, and moves and deletes reach open editors through
`flush_rekey` (design §18), since 2026-12-26 also those of the Outline, SilverBullet and
rpg-engine pulls, LSP renames and moves, and scripts. Steps 4 and 5 (2026-12-26) add the editor at `/app/<vault>/e/…`
with Vulcan's provider, CodeMirror 6 and Yjs undo, its offline, read-only, held, stale-copy,
orphan and over-size states, Vitest and the Playwright `coedit.spec.ts`, and tick 14.1's editor
component and 16.5's graceful degradation; the spec's §6 and §10, the guide
`docs/guide/web-editing.md` and the note-operations skill carry the settled contract. Three small
server changes came with it (a plain GET answers the join's refusal, `status` on join, and orphan
revival for "Recreate here"; design §18). Outside renames (2026-12-26) close it: a note renamed by
Git sync, Syncthing or `mv` while open is found by size and hash within a 10 s grace and followed
like a Vulcan move (design §9.4 and §18 "Outside renames"). **R2 is done.**

1. **Server core, no transport (M).** `vulcan-app::collab`: `CollabDoc` (UTF-16 offsets,
   normalization, epoch, per-run client ids, `LiveDocument`), the v1 update pre-parser with the
   identity and size checks, the protocol and epoch gate, awareness rewriting, and `CollabHost`
   (flush through `apply_note_set_expecting` with detection paused, outside writes through
   `LiveText::sync`, authority rechecks including live-frontmatter rules, limits) as a synchronous
   state machine; the `stale_content` code on the locked recheck in `notes`; the app claim.
   Tests: design §13 unit tests for offsets, normalization, validation (plus a fuzz target),
   `CollabHost` with a fake clock and file, outside writes, exclusion; the property test without
   restarts. Boxes: none yet (no endpoint); prepares 16.5 per-note documents and materialization.
2. **Update log and crash recovery (M).** `collab::log` (records, group sync, compaction, per-log
   locks, the epoch index), `collab::recovery` (replay, intent resolution, orphans, recovery
   records), parking and rollover, `vulcan doctor` checks (`collab_unflushed`,
   `collab_recovery`, `collab_recovery_failed`), and `vulcan web collab recoveries`. Tests: crash
   at every record boundary, fresh run ids after truncation, locked logs, epoch-keyed recreation;
   the property test with restarts. Boxes: 14.1 optional session persistence (crash recovery).
3. **Daemon transport (M).** Listener upgrades and the drain phase in `mcp_transport`,
   `vulcan-daemon::collab_ws` (upgrade authority, Origin in every auth mode, socket tasks with
   bounded queues, actor threads, the collab semaphore and limits), shutdown flushes, `presence` on
   `/app/live`, `flush_rekey` in `integrations::sessions` with the move and delete workflows and
   `live_editors` in their previews. Tests: HTTP-driver upgrade, authority, limits, slow consumer,
   profile-rule change, shutdown; fault injection across frames. Boxes: 16.5 WebSocket endpoint,
   server-managed per-note documents, sync protocol, presence awareness, materialization pipeline.
4. **Client editor (M).** `web/src/lib/collab/provider.ts` (Vulcan's provider), `editor.ts`
   (CodeMirror 6 with y-codemirror.next and Yjs undo), the `EditNote` view at `/app/<vault>/e/…`
   with status, presence, offline, read-only, stale-copy, orphan and over-size states, and the
   pinned packages. Tests: Vitest for the provider and stale decisions; Playwright
   `e2e/coedit.spec.ts` (two contexts typing, an outside write while open, offline and back, a
   server kill and restart, read-only profile, a HedgeDoc-held note, axe, CSP). Boxes: 14.1
   Markdown editor component; 16.5 graceful degradation.
5. **Spec and guide (S, with step 4).** Fold the settled parts into `docs/specs/web-app.md` §6 and
   §10, the user guide for the editor and recoveries, and the skill review (`docs/assistant/skills/`
   for agents writing to open notes).

### R3. Web app milestone 2: history and diff (M)

**Done (2026-12-25):** see ROADMAP 14.3.

A full per-note history timeline (extending `web_api::history`), side-by-side diff between commits,
a diff of pending changes, and restore through the note-write workflow. Boxes: 14.3 (all four).
Independent of R2; restore shares R1's write authority plumbing.

### R4. Phase 15 cross-connector integration tests and the hub gate (M–L)

**Done 2026-12-25:** see 15.10 in `docs/ROADMAP.md`.

Combined fixtures over the in-memory engines: a SilverBullet pull feeding an Outline publish through
`depends_on`, one note bound to HedgeDoc and Outline, a gitwiki subtree. Delete `cache.db` between
route runs for every connector (only HedgeDoc and calendars do so today), check CLI against REST JSON
for route plan and status, fill the per-connector gaps in the lifecycle tests, refresh
`docs/guide/information-hub.md` (stale "Planned frontmatter bindings" heading, no backup guidance),
then check the completion gate. Boxes: 15.10 (all seven). Risks: low (tests and docs), but it may
find real bugs; the trusted integration routes work touches the same route machinery.

### R5. Calendars: change-event fan-out and its follow-ons (L, split in three)

Per the 2026-12-16 handoff in 15.11.7 and the spec's Implementation notes: fan change events out on
the owner device right after the replica commit (skip baseline deltas unless a hook opts in), a
content-free `source.changed` hub record, the `on_source_change` hook, agenda and feed invalidation
by generation; then reminders for source events through the bot ledger; then live companion views
and a `doctor` check for stale sources and duplicate UIDs. Boxes: 15.11.7 fan-out, reminders, live
companion views, doctor, tests. Risks: the daemon test runtime and memory limits named in the
handoff; the hub record must match `docs/specs/agent-hub.md`. Parts 1 (fan-out), 2 (reminders) and 3 (live
companion views, the doctor check, tests) done 2026-12-25; what stays open in 15.11.7 needs Eric
(Stalwart, the JMAP spike).

### R6. SilverBullet Markdown and link semantics, SB.2 (L, split in two)

**Done 2026-12-25:** part 1 (the scoped mode, resolver, and anchors) and part 2 (SilverBullet rules on
every link surface, the remaining constructs, inert runtime content, `vulcan doctor --compat
silverbullet`, and the `silverbullet` fixture vault); see SB.2 in `docs/ROADMAP.md`.

The next step of the promoted SilverBullet order: a scoped SilverBullet compatibility mode in
`vulcan-core`, exact 3.0 link resolution with disagreement reports against Obsidian resolution,
`$anchor` and SilverBullet subpath indexing (extending `link_diagnostics`), Space Lua, Space Style
and `${…}` kept inert, `vulcan doctor --compat silverbullet`, and a `silverbullet` fixture vault.
Split: resolver and anchors, then constructs, doctor and fixtures. Boxes: SB.2 (all six). Unblocks
SB.3's link rewrites, SB.5.2's inbound transforms and SB.8's combined fixtures. Risks: the mode must
not change non-SilverBullet vaults; check resolution against upstream source
(`docs/investigations/silverbullet-3.md`).

### R7. Canvases and drawings in the REST API, search and export (S–M)

**Done 2026-12-25:** see 18.7 in `docs/ROADMAP.md`.

`/{id}/canvas` and `/{id}/canvas/{*path}` in the per-vault REST API under API-token profile guards,
matching `vulcan canvas --output json` and reusing the `vulcan-app` canvas service; a
`document_type` (`note`, `canvas`, `excalidraw`) on `SearchHit` and in the OpenAPI output; ZIP and
JSON exports carrying selected or linked `.canvas` and `.excalidraw` files the way attachments
travel (export only: device backups are Git refs and carry the files already). Boxes: 18.7 HTTP API
and export. Risks: the new `SearchHit` field touches many JSON snapshots; review the bundled skills.

### R8. Excalidraw read-only view in the web app, 18.8.3 (M)

**Done 2026-12-25:** see 18.8.3 in `docs/ROADMAP.md`.

`GET app/api/<vault>/excalidraw/<path>` modelled on `web_api/canvas.rs` (parsed elements, resolved
embedded files and element links, unreadable targets as `unavailable`, 404 outside read paths, 422
for invalid drawings) and a Svelte view drawing the elements as plain SVG on the canvas view's
pan/zoom surface, with embedded files and element links as app links. Boxes: 18.8.3 (all four).
Risks: a plain SVG approximation of the hand-drawn style is a Vulcan decision to state in the spec;
images in drawings must respect the CSP and read paths.

### R9. Web app milestone 2: editor assistance and properties form (M, after R2)

A web API adapter over `vulcan-app::editor::completion` for wikilink, heading, block and tag
completion in the CodeMirror editor; a live preview rendering the buffer through the existing
renderer under the editor-preview exemption (`docs/specs/wiki-shell.md` §3.5); a structured
properties form. Boxes: 14.1 live preview, wikilink and tag autocomplete, properties editor. Needs
R2's editor component.
Done (2026-12-26) on `task/vulcan-r9-web-editor-assistance`.

### R10. Calendars: tasks, JS API, free slots and mail-client lookup (L; two S quick wins)

Project VTODO through the existing recurrence engine and read CalDAV task lists into the agenda and
`task list` (CLI and MCP); `vault.calendar` and `vault.contacts` plus `dv.calendar()` and
`dv.contacts()` in the strict tier (this also closes 15.11.2's DQL item); `calendar free`; contact
lookup output for mutt and aerc. `calendar free` and the mail-client output are S and can go first.
Boxes: 15.11.8 except the inbox route. Risks: VTODO recurrence edge cases; the JS API must stay in
the modules the boundary guard allows; skill-impact review.
Done (2026-12-25) except the inbox route, on `task/vulcan-r10-calendar-tasks-api`.

### R11. SilverBullet route hardening and documentation (M)

The status, continue and abort conflict lifecycle for SilverBullet pull and mirror routes (reuse
Outline's); pull tests for listing drift (`listing_changed`) and interruption and resume; audit and
pin the event order of materialized pulls; a JSON, permission-denial and dry-run sweep over the
SilverBullet surfaces; the threat model (prompt injection in pulled pages), state recovery and
limitations docs; a push route in the opt-in conformance job (or narrow the advertised claim).
Boxes: SB.5.2 merge and tests, SB.8 event order, contracts, docs, version claim. Independent of R6.
Risk: the lifecycle touches the shared route machinery that the trusted routes work also edits.

### R12. Editor: mdbase enum completion and a standard token legend (S)

Complete frontmatter values from the `enum`, `const` and `oneOf` constraints of the note's matched
mdbase types (overlay frontmatter for unsaved buffers), and an `initializationOptions` flag mapping
Vulcan's semantic-token types to standard LSP types, used by the Vim plugin. Boxes: 9.40.5 enum
completion (its MDB blocker is gone) and 9.40.6 token legend. Risks: keep the legend additive to
protocol v1.

### R13. Phase 15 hardening bundle (S–M, splittable)

`sync_all` in Outline's `write_if_changed` for committable binding files; the native frontmatter
bindings column in the connector matrix (HedgeDoc offers it); connector-specific comparison of
opaque binding IDs; rpg-engine pulls files through the existing `get_file` instead of reporting
`files-not-pulled`; the opt-in SilverBullet, rpg-engine and HedgeDoc conformance runs in CI where
the upstream binaries allow. Boxes: 15.4 state storage, 15.1 matrix, 15.2 multiple bindings, the
file half of 15.8's rpg-engine mirror item, 15.8 mock servers and conformance. Risk: CI conformance
may have to stay opt-in.

### R14. Lifetime-scale render performance, QRY.10 (M)

Read inline expressions, Meta Bind fields, Numerals blocks, embeds and HTML renders through the
session snapshot instead of eager note loads (`dynamic_content.rs` `note_index_for`,
`html.rs` `load_with_guard`); keep task rows per note (or a task-date index) for the DQL `TASK` and
Tasks routes; record a first-scan baseline in `docs/performance.md`; use `RenderCache` for the LSP's
evaluated previews. Boxes: QRY.10 task routes, eager renders, scan profile, cached rendering (the
LSP half). Risks: QRY gates want differential tests and before and after timings; the web wiki half
of the cached rendering item waits for the wiki-shell slices.

### R15. Worldbuilding history checks and `sort_derived` refresh, WB.2 (M)

**Done 2026-12-25:** `wb check --since <rev>` (history codes over `Vulcan-MCP-Profile` trailers of
`agent = true` profiles), `history.playerBase` in `wb check`, `vulcan wb refresh`, and the refresh on
Vulcan's own managed writes (`refresh_sort_derived_in_writes`).

The four `history.*` warnings from the spec repository's `spec/diagnostics.md` (frozen codes after
reaching table canon, canon raised by agents, uncited items, player `.base` formulas reading GM
notes) over a Git base revision and the agent write log (profile names are in auto-commit messages
since 9.15.13), and a refresh that writes `sort_derived` (on `wb check --fix` or on Vulcan's own
writes, per `core-model.md`). Boxes: WB.2 history codes, `sort_derived`, history checks. Risk: the
spec is a draft; spec changes are Eric's.

## Further ready work, lower value or later

- Web app milestone 3 operator views: vault status, daemon health, token generation (S–M; 13.2).
  **Done 2026-12-26:** see 13.2 in `docs/ROADMAP.md`.
- Remote companion agenda and person views over a read-only `vat_` token (M; 15.11.4).
  **Done 2026-12-26:** see 15.11.4 in `docs/ROADMAP.md`.
- MkDocs publish-awareness diagnostic, links to files outside `docs_dir` (S–M; 9.39; scope `nav` first).
  **Done 2026-12-26:** `vulcan doctor`'s `mkdocs` section (nav entries and links leaving
  `docs_dir`); `nav` awareness in navigation commands and publication stays open in 9.39.
  **Done 2026-12-26 as well:** `vulcan site build` orders its explorer and previous/next links by
  `nav` (see 9.39 in `docs/ROADMAP.md`, which lists the surfaces considered and declined).
- Passive backend: report the status of `--no-sync` vaults as external (S; 12.9, the rest is done).
  **Done 2026-12-26:** see 12.9 in `docs/ROADMAP.md`.
- Typed graph and query projection of bindings (M; 15.2), proxy notes for opaque remote objects
  (M; 15.5, no connector needs them yet). **Bindings graph done 2026-12-26:** see 15.2 in
  `docs/ROADMAP.md` and `docs/specs/binding-graph.md`; 15.5 proxy notes stay open.
- OBS.1 boundary confirmations for QuickAdd and @ Symbol Linking (S, docs and a fixture).
  **Done 2026-12-26** with the rest of OBS.1: see `docs/design/obsidian-plugins.md`. Its §4
  renames and §8 follow-ups (a QuickAdd template choice's `{{VALUE}}` in the body, Seafile conflict
  copies in `doctor`, leftover Auto Link Title placeholders) are open.
- Daemon-backed LSP note store over client routing (M, low value at about 8 ms per direct read; 9.40.5).
  **Measured 2026-12-26, not pursued:** a routed read costs about 1.9 ms per round trip, as much
  as a whole warm LSP request (1.3–4.7 ms), so routing cannot speed the editor up; the box stays
  open with the numbers (`docs/investigations/lsp-daemon-note-store.md`).

## Needs a go-ahead or a decision from Eric

- **Phase 19 Gates A and B** (format core, strict ZIP validator, fuzzing; package substrate and the
  `vulcan apps` inspect, validate, pack and install subset; about 60 boxes, L plus M–L): settled
  in `docs/specs/vulcan-app/v1/` and startable, but nothing user-visible follows until Gate C, which
  the roadmap ties to Phase 17.1–17.5 (on hold since 2026-11-17). Start now, and should Gate C
  follow the web app in using permission profiles instead of Phase 17?
- 9.37 archival extraction investigation (L): ready, but check it is still wanted next to BlobForge
  and geth's large-collection ownership.
- Connector-neutral contracts refactor, 15.1 `ExternalObject` types and 15.6 shared planner (L,
  maintainability only, regression risk across five connectors).
- rpg-engine reviewed two-way mirror (15.8): still wanted given vault-led and app-led page ownership?
- 14.4 activity feed (web-app §9 maps it to milestone 2, §7 omits it); interactive Kanban drag and
  drop and advanced table editing (in no milestone); registering vaults and editing vault config from
  the browser (13.2; conflicts with 10.12's declarative `daemon.toml`).
- Promotion of candidate tracks: OBS.4–OBS.10, KNP, SB.6–SB.7, 12.24, the gix engine gate, the
  GitLab deploy-key adapter, Homebrew and WinGet.
- Needs Eric's hands: Stalwart credentials (gates 15.11.5 write-through and JMAP push), consented
  calendar exports (15.11.1), ChatGPT live acceptance (9.43.13), Obsidian oracle captures (MDB.8,
  QRY.10), Android and Windows certification (12.2, 12.12), new public repositories or registries
  (9.40.3 mirror, Zed and VS Code extensions).
