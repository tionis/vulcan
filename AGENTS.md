# Vulcan

Local-first Markdown information hub for Obsidian vaults and plain Markdown directories. Vulcan keeps the vault canonical, indexes it into a rebuildable SQLite cache, and provides graph queries, search, publication, automation, and plugin-compatible workflows. The roadmap expands this into a multi-vault daemon, device/file-tree synchronization, a web wiki, and explicit routes to external wiki and knowledge systems.

## Key documents

- `docs/design_document.md` — Full architecture and design decisions. Read this first for any non-trivial work.
- `docs/ROADMAP.md` — Phased task breakdown with checkboxes. Update task status as you complete work.
- `docs/specs/` — Normative contracts too detailed for the design document, including `git-sync-architecture.md` (an index over `specs/git-sync/`) for Git sync, the daemon runtime, services, and packaging.
- `docs/investigations/` — Dependency research (pulldown-cmark gaps, sqlite-vec build, parser comparison).
- `references/` — Plugin source repos and documentation (obsidian-dataview, Templater, obsidian-kanban, quickadd, tasknotes, obsidian-skills). Use these as authoritative references when implementing plugin compatibility.
- `docs/assistant/` — AGENTS.md template for user vaults and default skills shipped with Vulcan (relevant for 9.12 and 9.18.7 work).

## Repo dogfooding

When working in this repo, prefer using Vulcan itself to inspect and edit long Markdown docs such as the roadmap and design document instead of falling back immediately to ad hoc `grep`/`sed` flows.

- Use `vulcan note outline ./docs/ROADMAP.md` to discover semantic section ids and line spans.
- Use `vulcan note get ./docs/ROADMAP.md --section vulcan-implementation-roadmap/phase-9-cli-refinements/9-15-tasknotes-compatibility-primary-task-model@1866` to read one roadmap section without reopening the whole file.
- Use `vulcan note patch ./docs/ROADMAP.md --section <section-id-from-outline> --find 'old text' --replace 'new text' --dry-run` for surgical roadmap edits, then rerun without `--dry-run` once the patch is correct.
- Prefer `note get`/`note patch` with `--section`, `--heading`, `--block-ref`, or `--lines` for targeted work on large notes. This is good dogfooding and helps keep roadmap/design-document editing aligned with the intended agent workflow.
- Current ergonomics note: `note outline` and targeted `note get` work well for discovery and scoped reads. `note patch` is useful for stable exact-match edits, but checklist-heavy edits and text containing backticks or leading list markers can still be awkward because shell quoting and literal matching are fragile.
- Practical guidance: keep using `note outline` and `note get` to locate the exact section first. Use `note patch --dry-run` when the match text is simple and stable. If the edit is mostly checkbox churn or the quoting becomes brittle, it is acceptable to finish the edit with `apply_patch` after using the note commands to discover the right scope. Treat that fallback as a current UX gap to improve, not as a reason to skip dogfooding.

## Architecture

Three-layer model: vault (source of truth) → SQLite cache (rebuildable) → search indexes (derived).

Cargo workspace with crates:
- `vulcan-core` — Parser, indexer, data model, SQLite cache, file scanning, config, git integration, expression evaluator, query AST, DQL, DataviewJS (rquickjs), Kanban, TaskNotes, periodic notes, refactoring
- `vulcan-app` — Reusable synchronous application workflows that compose `vulcan-core` with filesystem mutation, plugin dispatch, config edits, scan refresh, and other non-UI orchestration
- `vulcan-app-package` — Vulcan App (Phase 19) package format: canonical manifest, BLAKE3 identities, strict ZIP validation, detached signature evidence, and the `ValidatedAppPackage` boundary; usable without any executable runtime
- `vulcan-embed` — Embedding provider trait, OpenAI-compatible provider, vector store abstraction
- `vulcan-cli` — CLI binary, command handlers, output formatting, TUI (note picker, bases TUI, browse TUI), JS REPL, and transport/presentation adapters over shared services
- `vulcan-daemon` — axum-based device-local daemon (`vulcan daemon start/install`): sync supervisor and job ledger, per-wiki watchers, companion HTTP/WebSocket transport, notification sinks, the per-vault REST API with API tokens, routed CLI reads, vault schedules, and batched auto-commits
- `vulcan-lsp` — Synchronous Language Server Protocol transport (`vulcan lsp`) over `vulcan-app::editor`, including the multi-root router; the only crate that knows LSP
- `vulcan-sync` — Synchronous sync backend contracts and the Git CLI engine (device safety snapshots, the branch lane, device refs); the Phase 12 Git baseline is implemented

Contributor boundary rule: new reusable business logic must not land in `vulcan-cli` unless it is clearly CLI/TUI-only. Prefer `vulcan-core` for reusable semantics and `vulcan-app` for reusable synchronous workflow orchestration.

## Critical constraints

- The vault is always the source of truth. The cache must be fully rebuildable from disk.
- Store both raw and resolved link representations. Never choose one or the other.
- `.obsidian/` is optional. The tool must work on any directory of Markdown files.
- Per-vault config lives in `.vulcan/` (cache.db + config.toml). Daemon config lives in `~/.config/vulcan/`.
- `sqlite-vec` is pre-v1 — always access through the `VectorStore` trait, never directly.
- Unsupported syntax surfaces as diagnostics, never silently ignored.
- Correctness and repairability over cleverness.
- `vulcan-core` stays synchronous. Async boundaries live in the daemon layer (`spawn_blocking`).
- Shell out to `git` CLI for git operations — avoid libgit2.
- Every CLI command must work without the daemon running (direct SQLite access).
- Device/file-tree synchronization and logical document exchange are separate abstractions. Sync backends replicate vault files; external connectors pull or publish selected documents through explicit routes.
- External knowledge exchange is hub-and-spoke: external systems import into the local vault and publish from the local vault. Do not relay one remote system directly into another or silently introduce bidirectional last-writer-wins behavior.
- Durable remote identity and reconciliation state belongs outside the rebuildable SQLite cache. Never add synchronization markers to note content or frontmatter solely as an implementation shortcut.
- **JS sandbox tiers** (from most to least restrictive): `strict` (computation plus cache-backed reads such as `dv.pages()` and queries; no raw file reads, writes, network, or host processes), `fs` (adds raw vault file reads such as `dv.io.load()` **and** vault write APIs such as `vault.create()`, `vault.patch()`, and `vault.transaction()`), `net` (adds `web.search()` and `web.fetch()`), `none` (removes runtime limits and exposes permission-gated host execution). Default is `strict`. Scripts and DataviewJS blocks inherit the configured tier; web tools require `net` or higher. Permission profiles still restrict paths, network origins, and execution at every tier. `docs/guide/sandbox.md` is the user-facing reference.

## Tech stack

- Rust edition 2021, MSRV 1.100, pinned by `rust-toolchain.toml`, ULIDs for all internal identifiers
- `pulldown-cmark` 0.13+ with ENABLE_WIKILINKS, ENABLE_GFM, ENABLE_MATH, ENABLE_FOOTNOTES, ENABLE_YAML_STYLE_METADATA_BLOCKS
- `rusqlite` with `bundled` feature, WAL mode, `user_version` pragma for migrations
- `sqlite-vec` 0.1.x for vector search (statically compiled from bundled C source)
- `blake3` for content hashing, `clap` for CLI, `ratatui` + `crossterm` for TUI
- `rquickjs` for the DataviewJS/Templater JS sandbox, always compiled in; only the `vulcan-core/src/dataview_js.rs`, `js_transform.rs`, `customjs.rs`, `numerals.rs`, and `vulcan-app/src/templates.rs` modules touch it directly (enforced by `vulcan-cli/tests/boundary_guard.rs`)
- `reqwest` for web search/fetch (blocking client, gated on `net` sandbox tier)
- **Feature flags:** `oauth`, `vectors`, and `web` (all default on). JavaScript is not optional: the `js_runtime` feature was removed (2026-11-27) because JavaScript became integral and the embedded engine adds only about 2 MB. `[js_runtime]` remains the config section for sandbox tier and limits.
- `axum` + `tokio` in `vulcan-daemon` only; planned: the web app in `web/` (Svelte 5, Vite, CodeMirror 6, embedded in the binary) and `yrs` (Yjs) for co-editing, per `docs/specs/web-app.md`

## Current implementation status

Phases 1–8 and the Phase 9 pre-daemon gate through 9.29 are complete, including the re-scoped external-agent integration and CLI polish. Optional follow-ons 9.30 (Outline publication), 9.31 (folder notes), and 9.41 (audience-safe publication: permission-bound publications, link redaction, the publication gate, and its doctor diagnostic) are complete. The agent hub (9.45, contract in `docs/specs/agent-hub.md`, code in `vulcan-app/src/hub/`) is implemented: topics, threads, inbox, subscriptions and files over a stream-store adapter (local log or PicoMQ), the MCP request log, SSE `/events`, the hub views of the web app (`<endpoint>/app/`, where `<endpoint>/hub` redirects), Telegram and webhook delivery, and the `vulcan hub channel` Claude Code channel. The mdbase candidate track has implemented discovery, bundled schemas, and schema validation; broader typed-collection interoperability remains candidate work. Phase 10 (daemon) is implemented except App endpoints, which wait for the Apps platform. Declarative device configuration (10.12: `daemon.toml` as the device manifest, `vulcan daemon plan|apply`, drift and `--prune`, `managed_by`) is implemented. The Phase 12 Git synchronization baseline (12.1–12.14), device identity (12.15), the device-key transport (12.21–12.22), and committed-history-only sync (12.23) are implemented, and the whole-worktree live mode and `"paths"` mode were removed (2026-11-24); key custody and management, synced secrets, Git-level artifact mergers, and selective materialization are on hold (see Phase 12 below). The codebase has:
- Full vault indexing with incremental scan, link resolution, graph queries, FTS5 search, vector search
- Bases evaluator with full expression language, formulas, and interactive TUI
- Canonical query AST shared across CLI, Bases, and API surfaces
- Query-driven mutations (`update`, `unset`) with dry-run support
- Browse TUI, note picker, auto-commit, templates, inbox, diff
- Performance optimizations (Aho-Corasick, graph caching, batch filtering)
- Dataview: inline fields, DQL parser/evaluator, DataviewJS (rquickjs sandbox), `file.*` metadata, ~60 built-in functions
- Templater: `<% %>` syntax, full `tp.*` API (native + JS modules), settings import
- Tasks plugin: query DSL, recurring tasks (RRULE), dependencies, custom statuses
- Kanban: board parsing, archive, CLI surface, settings import
- TaskNotes: task-as-note files, NLP creation, time tracking, pomodoro, reminders, Bases integration
- Periodic notes: daily/weekly/monthly with create/open/append/list, structured events, ICS export
- Unified settings import: `vulcan config import --all` with conflict detection, batch import
- CLI redesign and polish: note CRUD (`note get/set/create/append/patch`), refactor commands, JS runtime with REPL, web tools (`web search`/`web fetch`), git ops, structured `describe`/`help`, permission profiles, and MCP/external-agent surfaces
- QuickAdd: capture format compatibility and settings import
- Repo-level folder-note conventions, collision-safe conversions, and consistent publication hierarchy planning
- Outline-compatible ZIP export plus one-way, conflict-aware Outline publication with durable mappings outside the cache
- Initial mdbase discovery, pinned local schema bundles, and bounded JSON Schema validation

## Next implementation phases

See `docs/ROADMAP.md` for the full dependency graph and detailed task lists.

**Phase 10 — multi-vault daemon (mostly implemented):** The daemon hosts every registered vault with sync supervision, one index owner per vault, the companion transport, the per-vault REST API with API tokens, routed CLI reads (`--route`), vault schedules with repository or signed-commit trust, and batched auto-commits, all while preserving direct local CLI operation. Remaining: mounting Vulcan App endpoints (10.7.7, waits for the Apps platform), the last 10.8 trust-binding and failure tests, and a remote catalog discovery adapter.

**Phase 12 — device and file-tree synchronization:** The Git backend baseline is implemented (see `docs/specs/git-sync-architecture.md`). Device identity (12.15) and the device-key transport are implemented. The remaining items, native key custody and key management (12.16–12.17), synced secrets (12.18), the Git-level side of deterministic artifact mergers (12.19), and selective materialization (12.20), are **on hold** since 2026-11-17, as are 10.9's large-collection work, 17.1–17.2 and design document §4.7: geth (the Data Platform, designed in Grimoire) is to own vaults, replication, identity, access control and large-collection storage, and Vulcan becomes the knowledge layer over a directory of files. Git sync itself is not frozen (Eric, 2026-11-24): it serves Git-native repositories, a different use case from Syncthing and geth, so new Git sync work is welcome; the on-hold items stay on hold until reviewed one by one against geth. End-to-end encrypted near-realtime peer-to-peer Git is a low-priority candidate (12.24). The whole-worktree live mode (`sync.worktree = "all"`) and `"paths"` were removed (2026-11-24) with their conflict, proposal, merge-policy, checkpoint, and semantic-history workflows; committed-history-only sync (contract in `docs/specs/git-sync/none-mode.md`) is the only mode. This phase does not define logical wiki import/publication semantics.

**Phase 15 — external knowledge hub:** Add typed external-document bindings, explicit pull/push routes, durable reconciliation state, scheduling, and first-party connectors for Outline, HedgeDoc/HedgeSync, simple Git-backed wikis, and SilverBullet. All remote-to-remote flow passes through the canonical local vault. Calendars and contacts (15.11, contract in `docs/specs/calendars-and-contacts.md`) are read from CalDAV/CardDAV/webcal as read-only *reference sources* (design document §4.2): queried from a derived device-local replica, never materialized implicitly, never selected by outbound routes. Each collection has exactly one authority. Outline works end to end (scoped pull, conflict-aware publication, named routes with dependencies, budgets, daemon schedules, REST endpoints, and signed webhooks with loop prevention; 15.7 is complete); SilverBullet 3.0 pull, push, and reviewed mirror routes work (a space folder to and from a vault folder over the `/.fs` API, roadmap SB.5.1–5.4), and `vulcan export silverbullet-space` (`vulcan-app/src/export/silverbullet.rs`, SB.3) writes a selection as a space folder or archive for `silverbullet publish`; Git-backed wiki routes (`connector = "gitwiki"`, `vulcan-app/src/gitwiki.rs`) reuse those folder engines over a private per-route clone; the connector-neutral contract 15.1 and the other connectors (15.8) remain; 15.2's bindings and their typed graph (`vulcan graph bindings`, `file.bindings`, contract in `docs/specs/binding-graph.md`) are done. HedgeDoc routes (`connector = "hedgedoc"`, `vulcan-app/src/hedgedoc/`, contract in `docs/specs/hedgedoc-connector.md`) sync notes bound with HedgeSync's frontmatter property over the Rust `hedgesync-core` crate (pull, push, reviewed mirror, and importing unbound notes from the account's history) and `vulcan hedgedoc create|open` publishes single notes; `vulcan hedgedoc share|sessions|stop` holds live sessions in a terminal or, with `--daemon` or over REST, in the daemon, and `vulcan lsp` holds them on open editor buffers (`vulcan-lsp/src/live.rs`) through the connector-neutral live-document interface in `vulcan-app/src/integrations/live.rs`. The connector is complete. rpg-engine routes (`connector = "rpgengine"`, `vulcan-app/src/rpgengine/`, contract in `docs/specs/rpg-engine-connector.md`) pull a written wiki over rpg-engine's `/v1/sync` feed into a review folder and push audience-tagged notes as vault-led pages (If-Match conflicts, replaces on widening, files by BLAKE3), with `vulcan integration adopt|detach` handing pages over; a two-way mirror is not built.

**Phase 9.40 — terminal editor integration (implemented):** `vulcan lsp` (the `vulcan-lsp` crate over transport-neutral `vulcan-app::editor` services) and the in-repo `integrations/vulcan.nvim/`, `integrations/vulcan.vim/` (Vim 9 over yegappan/lsp), and `integrations/vulcan.el/` (Emacs 29+ over Eglot) plugins, which the binary ships and installs with `vulcan editor nvim|vim|emacs install`, and Helix configuration merged in by `vulcan editor helix install` (`integrations/helix/`). Remaining 9.40.5 items are blocked on OBS.2, the MDB items, and 10.5; a standalone plugin mirror repository is optional future work. See `docs/specs/editor-integration.md`.

**Candidate capability tracks:** Continue bounded mdbase and remaining Obsidian-plugin compatibility slices without making them serial blockers for the daemon.

## Key modules for new work

- `vulcan-core/src/expression/` — Bases expression evaluator (tokenizer, parser, evaluator). Shared with Dataview expressions.
- `vulcan-core/src/bases.rs` — Bases file parsing, evaluation, view management.
- `vulcan-core/src/query.rs` — Canonical query AST for CLI flags, JSON payloads, and Bases. DQL compiles to its own pipeline plan (`dql/compile.rs`) over the shared expression and filter engine.
- `vulcan-core/src/dql/` — DQL parser and evaluator.
- `vulcan-core/src/parser/` — Markdown parser pipeline, inline field extraction, list item/task extraction.
- `vulcan-core/src/dataview_js.rs` — DataviewJS rquickjs sandbox, `dv.*` and `web.*` JS APIs.
- `vulcan-core/src/properties.rs` — Property storage and typed projections.
- `vulcan-core/src/config/mod.rs` — `VaultConfig` struct. New config sections go here.
- `vulcan-core/src/kanban.rs` — Kanban board parsing and evaluation.
- `vulcan-core/src/tasknotes.rs` — TaskNotes file format, NLP creation, time tracking.
- `vulcan-core/src/periodic.rs` — Periodic note discovery, resolution, and structured events.
- `vulcan-core/src/refactor.rs` — Vault-wide refactoring passes and suggestions.
- `vulcan-core/src/folder_notes.rs` — Configured folder-note conventions and hierarchy semantics.
- `vulcan-core/src/mdbase.rs` — mdbase discovery and typed schema validation foundations.
- `vulcan-core/src/silverbullet/` — SilverBullet 3.0 link semantics for `[silverbullet]` space folders: the reference grammar, the resolver (checked against upstream's fixture), anchors, scopes, disagreement reports against Obsidian resolution, the inert constructs scanner, the cache-backed `SpaceLinks` every link surface uses, and the `doctor --compat silverbullet` report (SB.2).
- `vulcan-app/src/export/` — Reusable publication and export planning, including Outline ZIP layout.
- `vulcan-app/src/publish/outline/` — Outline API client, planning, durable mappings, and one-way reconciliation.
- `vulcan-app/src/integrations/contract.rs`, `integrations/planner.rs` — Connector-neutral types (`ExternalObject`, `ExternalRevision`, `ConnectorError`, the `PlanVerb`/`PlanAction` plan vocabulary every connector action implements) and the shared push decisions (`decide_push`, `decide_departure`) SilverBullet push (and Git wiki routes) use; rpg-engine, Outline, and HedgeDoc keep their own planners by decision (reasons in ROADMAP 15.6). Pin a connector's reports with a golden (`integrations::golden::assert_golden`, `VULCAN_BLESS=1` rewrites) before refactoring its planner.
- `vulcan-app/src/integrations/connectors.rs` — One descriptor per connector (family, route modes, applicable route fields, capabilities); route validation and the `docs/reference/connectors.md` matrix read it. Add a descriptor before wiring a new connector.
- `vulcan-app/src/silverbullet/` — SilverBullet 3.0 client plus the folder pull, push, and mirror engines behind the `SpaceApi` trait.
- `vulcan-app/src/hedgedoc/` — HedgeDoc connector: binding reading, the per-note route engine behind the `HedgeDocApi` trait, route state, and the `hedgesync-core` client.
- `vulcan-app/src/rpgengine/` — rpg-engine connector: the `/v1/sync` client behind the `RpgEngineApi` trait (reads and writes; `MemoryRpgEngine` models the server for tests), the feed-following pull engine, the push engine (`push.rs`, with the outbound projection in `outbound.rs`), adopt and detach (`bind.rs`), route state, and the canonical-Markdown transform. Contract in `docs/specs/rpg-engine-connector.md`.
- `vulcan-core/src/binding_graph.rs`, `vulcan-app/src/binding_graph/` — The binding projection: typed edges between notes and remote objects from frontmatter and every connector's route state (`route_bindings` in each connector's `state.rs`), the `binding_edges` cache table, and doctor findings.
- `vulcan-app/src/gitwiki.rs` — Git-backed wiki connector: a private per-route clone implementing `SpaceApi`, fetched and rebased before runs and committed and pushed after.
- `vulcan-app/src/notify/` — The notification pipeline (`docs/design/notifications.md`, slices 1–2 done): the record and its actions, router, mail renderer, the device-local SQLite outbox (with action tokens and reminder ledgers), the SMTP channel and the Home Assistant channel with its websocket press listener; the daemon's producers, sending loop, press handling and `reminder` producer are in `vulcan-daemon/src/notify_worker.rs` and `notify_worker/`.
- `vulcan-cli/src/commands/` — Command handler modules (one per command group).
- `vulcan-cli/src/bases_tui.rs` — Bases TUI with editor handoff.
- `vulcan-cli/src/browse_tui.rs` — File browser TUI.
- `vulcan-cli/src/js_repl.rs` — JavaScript REPL for `vulcan run --repl`.
- `vulcan-cli/src/template_engine.rs` — Templater-compatible template processing.
- `vulcan-cli/src/serve.rs` — Single-vault HTTP server. Will be superseded by daemon.

## Conventions

- `--output json` on all commands. Line-delimited JSON for streamed output.
- `--dry-run` on all mutating commands.
- All CLI commands must work in non-interactive mode (no TTY prompts).
- Tests alongside code. Integration tests use fixture vaults in `tests/fixtures/vaults/`.
- Schema migrations use `PRAGMA user_version`. Additive migrations preserve data; breaking migrations trigger rebuild.
- Daemon REST API response format matches CLI `--output json` format.
- Auto-commit is always opt-in and suppressible with `--no-commit`.

## Workflow

### Write tests for every change

Every new feature, bug fix, or behavioral change must include tests. Do not defer testing to a later commit.

- **New functions/modules:** add unit tests in the same file or a `tests` submodule.
- **New CLI commands or changed output:** add or update integration tests (often snapshot-based JSON output tests in `vulcan-cli/tests/`).
- **Parser or indexer changes:** add test cases to the relevant fixture vault or create a new fixture vault if needed.
- **Bug fixes:** add a regression test that would have caught the bug.
- **Config changes:** test both default values and explicit overrides.
- If a change cannot be meaningfully tested (e.g. pure formatting), note why in the commit message.

### Keep bundled agent skills current

Every user-facing feature or behavioral change must include a skill-impact review during the same
item of work:

- Inspect `docs/assistant/skills/` for an existing skill whose discovery description, tools,
  workflow, examples, or guardrails are affected. Update it in the same commit when the change
  would alter how an external agent should choose or safely use Vulcan commands.
- Prefer extending an existing skill when the capability belongs to its established workflow.
  Add a new skill only for a distinct, reusable workflow with a discriminating trigger; do not
  create skills for internal implementation details or roadmap-only capabilities.
- New bundled skills must be registered in `BUNDLED_SKILL_FILES` in
  `vulcan-cli/src/commands/agent.rs` so `vulcan init --agent-files` and
  `vulcan agent install` actually ship them. Their `SKILL.md` frontmatter must include
  `metadata.vulcan.managed: true`; user-created and example skills must omit that reserved marker.
  Update installed-payload, managed-refresh, user-collision, and discovery tests.
- Validate changed skills in their installed `.agents/skills/<name>/SKILL.md` form. Tests should
  cover meaningful command/workflow availability rather than incidental prose formatting.
- If agent-facing invariants or the general harness contract change, also review
  `docs/assistant/AGENTS.template.md` and the relevant assistant integration documentation.

### Commit after each completed item

Commit each discrete feature, fix, or roadmap item as its own commit once it passes all checks. Do not batch unrelated changes into a single commit. Each commit should be a self-contained, working state.

### Before committing

**Always run before committing or submitting changes:**

```sh
cargo fmt --all                  # format all crates
cargo clippy --workspace --all-targets -- -D warnings   # lint all targets — treat warnings as errors
cargo clippy --workspace --all-targets --no-default-features -- -D warnings   # lint feature-gated code paths too
cargo test --workspace           # run all tests
```

If you changed the web app (`web/`), also run `mise run web` (or `npm ci && npm run check && npm test && npm run build` in `web/`); the daemon embeds `web/dist/`, and without a build it serves a not-built notice, so Rust checks pass either way.

If you changed a specific crate, at minimum run tests for that crate (`cargo test -p vulcan-core`). Run the full workspace test suite before committing.

Fix any formatting, lint, or test failures before committing. Do not skip these steps — CI will catch them and the resulting back-and-forth wastes time.

## Testing

- Unit tests for every module.
- Integration tests against fixture vaults: `basic/`, `ambiguous-links/`, `path-links/`, `mixed-properties/`, `broken-frontmatter/`, `move-rewrite/`, `bases/`, `dataview/`, `attachments/`, `refactors/`, `suggestions/`, `tasknotes/`.
- Reindex idempotency: index twice, assert identical state.
- Move roundtrip: move then move back, assert original link text restored.
- JSON output snapshot tests for CLI commands.
- Tests never touch the real user's state. Spawn `vulcan` with `vulcan_test_support::vulcan_command()` or pass `vulcan_test_support::user_dir_env()` to the command (a test's own `env` calls after it still override), and keep in-process state in a temporary directory. `scripts/test-home-guard.sh cargo test -p <crate>` runs a suite with `HOME` and the XDG directories pointed at an empty directory and fails if anything appears there; CI runs the suites under it.
