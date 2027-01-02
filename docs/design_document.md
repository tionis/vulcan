# Design Document
## Local-first Markdown information hub with a rebuildable graph cache

**Implementation brief for the engineering agent**  
Created: 19 March 2026<br>
Last architecture/status reconciliation: 28 September 2026

User-facing CLI usage, filter syntax, and examples are documented separately in `docs/cli.md`. This document focuses on architecture and design decisions.

> **Recommended direction:** Build a single-binary CLI in Rust, treat the vault as the source of truth, use SQLite as a rebuildable graph/content/property cache, and add vector search as a second derived index. Prioritize correctness of link semantics, incremental invalidation, and property normalization over feature breadth.

## Decision summary

- **Binary name:** `vulcan`
- **Primary language:** Rust (edition 2021, MSRV 1.100, pinned by `rust-toolchain.toml`) — Best fit for a fast, portable, single-binary CLI with strong text processing and SQLite integration. CI compiles the full workspace on the MSRV so transitive dependency updates cannot raise it silently.
- **Workspace layout:** Cargo workspace with `vulcan-core` (parser, indexer, data model, cache, query/search/graph/task semantics), `vulcan-app` (reusable synchronous workflows and MCP dispatch), `vulcan-embed` (embedding providers and vector stores), `vulcan-cli` (CLI, TUI/editor integration, and stdio adapter), `vulcan-daemon` (async hosting, MCP HTTP/OAuth, and supervision), `vulcan-sync` (synchronous sync engine), and `vulcan-secrets` (device-local custody). Keep reusable business logic in `vulcan-core` or `vulcan-app`; keep terminal/runtime shells outside those crates.
- **Internal identifiers:** ULIDs — sortable by creation time, compact, no hyphens. Use the `ulid` crate. Cryptographic device identities are the deliberate exception: they are derived from an Ed25519 SSH public key as specified in `docs/specs/device-identity.md`.
- **Device identity:** One cryptographic installation is one Ed25519 SSH keypair; a physical machine or friendly name is not that identity. Its versioned, Git-ref-safe ID is the full SHA-256 digest of the canonical SSH public-key wire blob encoded as lowercase unpadded Base32. A different key is a different device. Explicit replacement and independent re-enrollment must ship before device-key-backed access becomes required; no identity continuity is inferred. Initial identity does not imply trust, ownership, authorization, transport configuration, or signature verification.
- **Device key custody:** Identity, custody, usage, and trust are separate. A protected OpenSSH file is the portable unattended baseline; native stores are opt-in, and generic external agents are interactive-only under `docs/specs/device-key-custody.md`. Moving the same key preserves the ID and checks dependent operations before switching; migration retains the old copy for separate cleanup. Unknown prompt capabilities prevent unattended use, and unavailable custody never triggers fallback or replacement.
- **Cryptographic key management:** The keychain is a byte-custody backend. `KeyManager` in `docs/specs/key-management.md` uses typed operations, exact usages, separate sensitive-role keys, and intersected caller/local/registry/resource permissions. A registry starts with one owner; any enrolled administrator can sign a change using ordinary Git SSH signatures and linear parent-authorized history. Devices use last accepted permissions offline without automatic expiry, and enforce revocations when updates arrive; revocation latency is therefore bounded by synchronization, not by time (see §4.3, *Revocation and offline replicas*). Disconnected replicas retain pending changes for explicit reconciliation and publication. Consumer adapters must preserve these semantics and resource restrictions; existing authentication and updater trust remain independent. The key registry authenticates devices and signers and scopes key usage; it never grants vault capabilities.
- **Optional synced secrets:** The accepted follow-on in `docs/specs/key-management.md` and Roadmap 12.18 uses one dedicated native age recipient per secret, reusable across secrets. Sync carries versioned ciphertext records and public key references; private age identities are shared out of band and imported into device-local custody. Reads work offline, and missing keys leave records locked without blocking sync. Secret-access registries, automatic distribution, recipient management, and rotation workflows are deferred. Sharing a key grants access to all accessible versions encrypted for it; later registry removal cannot undo that access.
- **Local data directory:** `.vulcan/` in the vault root, containing `cache.db` (SQLite cache on desktop), `config.toml` (shared vault configuration), optional `config.local.toml` (device-local overrides), and non-cache durable workflow state where required. On Android, the rebuildable SQLite cache, vault write lock, mdbase transaction state, and integration/Outline state live in per-vault Termux state so WAL, file locking, and state-directory sync do not depend on shared storage. Canonical Markdown remains in the shared worktree; mdbase writes fail before mutation if that worktree cannot sync directories. Direct commands are vault-scoped; the planned daemon adds a separate user-level multi-vault registry without making it canonical content storage.
- **Core storage:** SQLite — Excellent embedded relational store for cache tables, FTS, metadata, and query planning.
- **Full-text search:** SQLite FTS5 — Good hybrid-search partner; external-content mode avoids duplicating large text bodies.
- **Vector search:** `sqlite-vec` behind an abstraction — Keeps the solution embedded and local while preserving the option to swap backends later.
- **Property model:** Hybrid JSON + relational projections — Preserves loose Obsidian semantics without making query performance or typing unmanageable.
- **Correctness model:** Watcher + periodic reconciliation — File watchers improve freshness but should not be treated as a sufficient source of truth.
- **Remote change discovery:** The daemon polls each Git wiki's remote adaptively, from `sync.poll_min_seconds` after activity back to `sync.poll_max_seconds` when idle; an unchanged poll is one remote round trip. The earlier HTTPS long-poll wake-up advertisement (`refs/vulcan/notifications`) was retired because it needed per-repository forge webhooks and a relay and fought forge permissions; Git remains the only source of state.
- **Information-hub model:** The materialized Markdown vault is the canonical interchange point. Device sync replicates that working tree; external document bindings and content routes import or publish logical documents through connector adapters. External systems never synchronize through SQLite or relay directly through Vulcan without an inspectable local state. Read-only *reference sources*, such as remote calendars, address books and feeds, may be queried from a derived device-local replica without materializing notes. Nothing outbound ever selects from them (§4.2; calendars and contacts in [the calendars and contacts contract](specs/calendars-and-contacts.md)).
- **Managed-directory direction (planned, Roadmap 10.9 and 12.20):** Keep knowledge bases central while reusing directory management and file synchronization for document/media collections and other repositories. Markdown indexing is an optional capability. Separate the logical canonical file tree from each device's selected materialization; absence outside that selection is never a deletion. Keep this in the existing project until concrete reuse justifies extraction.
- **Vulcan App storage model:** Apps declare bounded logical stores rather than receiving paths or generic SQLite authority. Engine, authority, scope, replication, visibility, retention, schema, limits, canonical representation, and local materialization remain independent. mdbase is preferred for wiki-native structured knowledge; private SQLite serves substantial local/cache workloads; canonical SQLite remains an explicit conflict-reviewed vault artifact; immutable event sets serve audit, history, and reducer-shaped domains; replicated database change sets serve multi-writer relational domains; and Automerge documents serve bounded document-shaped application state. The latter three remain experimental behind Vulcan-owned format, adapter, merge, and conformance contracts.
- **Capability and compatibility model:** Design stable CLI, config, API, and domain boundaries around native Vulcan capabilities. Obsidian plugins and other tools contribute optional persisted-format adapters, settings importers, migration aliases, providers, and conformance profiles; they do not define Vulcan's product taxonomy or cap what a native workflow may do.
- **Authorization model:** Resolve all human, group, agent, automation, share, and service authority from typed, vault-canonical capability objects. Delegation may only attenuate authority. A reserved authorization namespace and dedicated mutation workflows protect those objects across WebUI/API/managed-sync paths; direct filesystem control remains trusted. Roles and ACL-like administration views are convenience projections over the grant graph, while runtime enforcement continues through `PermissionGrant`, `PermissionGuard`, and `PermissionFilter`. Capability grants are unsigned vault objects; the signed key registry above only authenticates *who* changed them when a governed ingress policy requires signatures (§4.3).
- **Chunk sizing:** Chunk sizes are configured in characters (`chunking.target_size`, default 4000 characters, estimated at 4 characters per token ≈ 1000 tokens). Embedding requests cap each input at the model's `max_input_tokens` using a script-aware version of that estimate (alphabetic text ≈ 4 characters per token; CJK, kana, Hangul, Thai, emoji and similar dense scripts ≈ 1 character per token) and report truncated chunks. Chunk sizing still uses the flat character estimate, so dense-script chunks hold more tokens than the nominal target and rely on that cap. A lightweight tokenizer may replace the estimate later for model-specific accuracy.
- **Terminal editor integration (planned, Roadmap 9.40):** An editor-neutral, synchronous `vulcan lsp` stdio server gives Neovim, Vim, and other LSP clients link navigation, backlinks, completion, diagnostics, link-safe renames, and rendered query blocks. Unsaved buffers are an in-memory overlay that never reaches the cache, open files are only changed through versioned editor edits, and the server works without a daemon. `vulcan.nvim` stays a thin UI layer. See [the editor integration contract](specs/editor-integration.md).
- **CI:** GitHub Actions (`cargo test` + `clippy` + `fmt --check`), structured for future migration to Forgejo CI.

## 1. Project context and problem statement

The goal is to build a local-first information hub for Obsidian vaults and plain Markdown directories that does not depend on a live desktop Obsidian instance. The tool should support graph-aware operations such as backlinks, link fixing during moves, graph walking, property and Bases-style querying, full-text search, and semantic retrieval over note content. It should also let the canonical local vault exchange selected documents with external knowledge systems without turning their databases or Vulcan's cache into competing authorities.

The official Obsidian CLI controls the desktop app and requires the Obsidian app to be running; Obsidian also documents a separate Headless client for independent operation.[1][2]

The architecture should therefore assume that all semantics must be derived from vault contents on disk rather than delegated to a running Obsidian process. This makes parsing fidelity, cache invalidation, and repairability core design concerns rather than implementation details.

The same rule applies to integration: remote content is pulled into an explicit local namespace or proxy note before it becomes input to another route, while outbound publication is derived from selected canonical notes. Device synchronization and external knowledge-system reconciliation are related operationally but remain different architectural layers.

## 2. Primary use cases

The first release should optimize for practical vault engineering tasks instead of perfect parity with all Obsidian behavior.

- Resolve and query the note graph: backlinks, outgoing links, embeds, orphan detection, ambiguous targets, alias resolution.
- Perform safe file moves and renames with link rewriting across body text and properties.
- Provide fast content lookup: exact search, hybrid search, semantic similarity, near-duplicate detection, clustering, topic exploration.
- Expose structured querying over note properties and file metadata.
- Parse and query a useful subset of Obsidian Bases files, which are stored as `.base` YAML files and define views, filters, and formulas.[3][4]
- Support Dataview-style inline fields (`key:: value`) and Dataview Query Language (DQL) as a query surface, since many vaults depend on these conventions for metadata and dynamic views.[17]
- Let users treat a vault as a dynamic, queryable document database with saved views, ad hoc queries, and safe edit workflows.
- Offer an implementation-friendly automation surface for scripts, agents, and shell workflows.
- Migrate useful plugin-authored vault conventions into coherent native capabilities that remain usable without Obsidian, while preserving explicit adapters for users who need upstream format or behavior compatibility.
- Keep the materialized vault synchronized across devices through replaceable file-tree backends without making remote storage visible as partial cache state.
- Bind Markdown notes to external documents through portable frontmatter or durable route mappings, including reference, publication, import, mirror, and proxy relationships.
- Import selected content from systems such as SilverBullet or Git-backed wikis, inspect and edit it locally, then publish selected local content to systems such as Outline or HedgeDoc through explicit conflict-aware routes.

## 3. Non-goals for the initial implementation

Do not aim for full visual or behavioral parity with the Obsidian desktop app in version 1.

- Perfect rendering parity with every community plugin.
- Reproducing the entire interactive Bases UI in version 1.
- Supporting arbitrary plugin-defined syntax extensions during initial indexing.
- Reproducing each plugin's command names, configuration layout, implementation limits, or unrelated editor semantics as Vulcan's permanent public model.
- Using the cache as the authoritative source for note contents.
- Building a distributed service before the local architecture is stable.
- Treating a connector that supports both pull and push as implicit conflict-free bidirectional synchronization.
- Relaying content directly from one external system to another without a materialized, inspectable local vault state and separately journaled route operations.

Version 1 should be a local, rebuildable, correctness-oriented indexing and query tool.

## 4. Recommended architecture

Use a three-layer architecture.

### Layer 1: Vault source of truth
The filesystem is canonical. Markdown notes, attachments, and `.base` files remain authoritative. If an `.obsidian` directory is present, its configuration is read to improve link resolution and property typing fidelity; if absent, the tool operates with sensible defaults. This means Vulcan works on any directory of Markdown files, not only Obsidian vaults.

The planned selective-materialization model qualifies completeness, not file authority: local files remain authoritative for local edits, but a partial device's directory listing is not the complete vault inventory. The accepted Git tree plus verified local changes represent logical contents; durable device-local selection and recovery state explain which paths are materialized. SQLite is never authoritative for either content or selection. A cache rebuild covers the locally available knowledge subset and reports incomplete coverage without downloading the rest implicitly.

### Vaults nested in larger repositories

A vault is frequently one directory of a larger repository, for example the `docs/` directory of an MkDocs site or a notes folder beside source code. The vault root remains the unit that Vulcan indexes, resolves links against, and mutates; the repository is context:

- **Repository pointer.** A repository states where its vault lives with a `.vulcan.toml` at its root containing `vault = "docs"` (a relative path of normal components naming an existing directory). `vulcan init --repository-pointer` writes it for a nested vault and never overwrites a pointer that names another directory. Invalid pointers are reported rather than silently ignored.
- **Vault discovery.** A vault is selected by registry ID (`--vault`, `VULCAN_VAULT`) or by root directory (`--root`, `VULCAN_ROOT`). Without either, commands walk up from the current directory (which `-C <dir>` changes, as in Git); the first directory holding a pointer or a `.vulcan/` directory decides (a pointer wins over `.vulcan/` beside it). Otherwise they use the `docs_dir` of an enclosing MkDocs project when started at its project root or inside its docs directory, then the current directory. Discovery is filesystem-only, never crosses a Git work-tree root, and never adopts the user's home directory from below it. An explicitly named directory that holds a pointer but no `.vulcan/` resolves to the pointed vault. `vulcan init` never adopts an ancestor `.vulcan/` vault but does follow a pointer and MkDocs `docs_dir`, so running it at an MkDocs project root initializes `docs/`. MkDocs configuration is read only for its top-level `docs_dir`, since it commonly contains Python-specific YAML tags.
- **Ignore rules.** Scanning applies `.gitignore` files between the enclosing work-tree root and the vault, in addition to the vault's own, so generated or scratch files ignored by the repository stay out of the index. A vault directory that the repository ignores as a whole is still indexed.
- **Links.** A relative link that climbs above the vault root (such as `../README.md` from an MkDocs page) is reported as leaving the vault rather than clamped to the vault root, where it could silently resolve to an unrelated note.
- **Git commands.** `vulcan git status/diff/log/blame/commit` and auto-commit are scoped to the vault prefix and report vault-relative paths; files outside the vault are never staged. `vulcan status` and `vulcan init` report the repository root, vault prefix, enclosing MkDocs configuration, and layout hints (for example that MkDocs would publish `AGENTS.md`).
- **Registration.** `vault add` and `vault clone` resolve a named repository root through its pointer, register the vault directory as the wiki path, and record the enclosing Git work tree separately (`work_tree`) for Git-specific operations such as detached-Git recovery and repository status.
- **Sync.** Device synchronization moves the commits of the enclosing repository's checked-out branch. Sync configuration and the vault write lock come from the initialized vault, while the journal and retained legacy conflict records are keyed on the repository root so every sync workflow sees the same state. The vault cache is refreshed after the branch moves.

### Layer 2: SQLite cache
SQLite stores the derived graph, parsed metadata, chunks, search indexes, property projections, diagnostics, and rebuildable execution projections. This database must be fully rebuildable from canonical files plus any explicitly durable non-cache identity/reconciliation state. Remote mappings, conflict bases, operation journals, credentials, and other facts that cannot be reconstructed safely never live only in `cache.db`.

### Layer 3: Search/index extensions
FTS and vector search sit on top of the cache as additional derived indexes, not as replacements for the relational model.

### Operational flow
1. Initial full scan.
2. Parse and index changed files.
3. Resolve links and graph edges.
4. Refresh full-text and vector indexes for changed chunks.
5. Start a watcher for freshness.
6. Periodically reconcile against a cheap recrawl to repair missed or reordered events.

This model keeps correctness and recovery simple: if the cache becomes stale or a parser changes, rebuild it.

Cache-backed CLI commands may also trigger an incremental scan before reading from the cache. One-shot commands should block until the scan finishes; long-lived TUIs such as `browse` may open immediately on the current cache and refresh in place when a background scan completes. This freshness policy should be configurable per vault and overridable per invocation.

### Concurrency and write serialization

SQLite in WAL mode supports concurrent readers alongside a single writer. The implementation should adopt an explicit write-serialization strategy rather than relying on SQLite's busy-wait behavior.

Recommended approach:

- Use a single writer connection for all cache mutations. Read-only queries (backlinks, search, property lookups) may use separate connections concurrently.
- CLI-initiated mutations such as `move` or `reindex` must acquire an application-level write lock before beginning their transaction. If the watcher is mid-update, the CLI command waits; if a CLI command is running, the watcher queues events and replays them after the lock is released.
- The watcher should batch file system events into coalesced changesets before acquiring the write lock, rather than taking a write lock per event.
- Vault-mutating operations (move, rename) must be atomic from the user's perspective: update the filesystem first, then update the cache within a single transaction. If the cache update fails, the filesystem change has already happened and the next reconciliation will repair the cache.
- Reconciliation only repairs the cache, never the vault, so multi-file vault mutations need their own recovery. A move first re-reads every file it will rewrite and refuses with a concurrent-modification error if any changed since planning, because external editors do not honor Vulcan's lock. It then writes a device-local move journal (original and planned contents plus the source/destination pair) before the first mutation. A failure mid-apply restores the files already changed. If the process dies before every file change has landed, the next move or scan rolls the journal back before doing anything else. Once the changes have all landed, the journal is marked applied and kept until the rename-aware scan commits, so a crash in that gap still preserves the moved document's identity. Journal paths are untrusted input: they must be normalized vault-relative paths, and recovery uses only the vault-contained file helpers. Rollback restores a file only while it still holds its original or Vulcan's planned bytes. The moved file itself goes back only while it matches the recorded source hash. A partial destination copy is removed. Edits made after an interruption always win. The same rewrite journal (`vulcan-core/src/rewrite_journal.rs`, an ordered list of move and rewrite steps rolled back newest first) carries every other multi-file refactor: alias, heading, block-ref, and property renames, tag merges, bulk property sets, bulk replace, link mentions, and folder-note conversion, whose moves run in one journal session with a scan after each move so later moves plan against current links. Each refuses a stale file before writing, restores the files already written on failure, and is rolled back by the next scan, move, or refactor after a crash, which also repair the vault before planning. Unlike the ordinary-write batch, which rolls forward and holds at most 32 changes, the rewrite journal has no size limit, so a vault-wide refactor stays atomic.
- A full rebuild currently runs as one transaction, so WAL readers keep seeing the previous complete snapshot until it commits and never observe a partial graph; the cost is that the write lock is held for the whole rebuild. Batch embedding commits per provider batch, so semantic results may omit chunks that are not embedded yet while indexing runs. If full rebuilds are ever split into chunked commits to shorten lock hold times, readers must be told the cache is mid-rebuild (for example via a rebuild marker surfaced in JSON output) rather than being handed an incomplete graph as if it were complete.
- A scan into a cache without documents (the first scan, or a full rebuild of an empty cache) runs through a rollback journal instead of the WAL (`CacheDatabase::with_journal_for_first_fill`): a rollback journal records only the pages the database had when the transaction began, so the cache is written once instead of into the WAL and again by the checkpoint at the commit. A crash or a stopped scan rolls back to the empty cache through the journal. Readers are locked out while it writes (one that waits longer than the busy timeout gets a busy error) instead of seeing the empty cache; when another connection prevents the switch, the scan runs in WAL mode as usual. The WAL is restored afterwards.
- Never assume two concurrent CLI invocations coordinate with each other. If a user runs `move` in one terminal while `scan` runs in another, both must serialize through the same write lock. Use SQLite's `busy_timeout` as a backstop, but prefer the application-level lock to give better error messages.

### Workspace crate boundaries

The workspace boundary contract for the current and upcoming phases is:

- `vulcan-core` owns parser/indexer semantics, query and expression evaluation, cache abstractions, config models, shared backend logic, and serializable domain request/response types that are not tied to a transport.
- `vulcan-app` owns reusable synchronous workflow orchestration that composes `vulcan-core` with filesystem mutation, plugin dispatch, scan refresh, config-file mutation, packaging, and other non-UI application services.
- `vulcan-secrets` owns bounded synchronous opaque-secret custody below application workflows: redacted/zeroizing values, closed provider references, and protected-file storage. It has no vault, OAuth, signing, or authorization semantics; native keychains and device-key provider integration remain separate roadmap work.
- `vulcan-cli` owns `clap` parsing, terminal I/O, TUI state, editor/browser launching, shell completions, and human/JSON rendering. It should call shared services rather than becoming the primary home of business logic.
- `vulcan-daemon` owns long-lived transports, async boundaries, background scheduling, HTTP/WebSocket endpoints, and adapter/runtime state that should not live in the CLI or rebuildable cache.
- The planned `vulcan-lsp` library (Roadmap 9.40) owns the synchronous, client-owned LSP stdio transport: protocol types, position-encoding negotiation, request routing, and `WorkspaceEdit` assembly. It depends on `vulcan-core` and the transport-neutral `vulcan-app::editor` services, never on `vulcan-cli` or `vulcan-daemon`, and neither core nor app may depend on LSP types (see §4.9).
- The migration from today's daemon and CLI-owned listeners to one reusable host follows the
  [unified hosting contract and inventory](./specs/unified-hosting.md). Resident services come only
  from device configuration; foreground hosts remain invocation-local; direct finite commands and
  MCP stdio remain daemon-independent. The contract fixes service identity, lifecycle, routing,
  ownership, execution context, shutdown, and compatibility before transports are moved.
- Git-backed device synchronization (Roadmap 12.1–12.14) is committed-history-only and implemented across three owners. `vulcan-sync` holds the synchronous backend contracts and the fixed-argument Git CLI engine: alternate-index capture of a device safety snapshot that never touches the user's normal index, a versioned ref namespace, optional per-device remote safety heads, and the branch lane (fetch, fast-forward or the configured `sync.branch_pull` strategy, leased push). `vulcan-app` owns the finite sync transaction and everything that must survive interruption: device-local journals under the platform state directory, read-only and archivable legacy conflict records, and the branch-conflict replay workflow. `vulcan-daemon` only schedules and observes: it runs as `vulcan daemon start` or as a native per-user service, owns per-wiki watchers and Git-ref watches, adaptive polling, the job ledger, notification sinks, the loopback companion transport, batched auto-commit, and the opt-in branch-replay conflict worker, and always invokes the same finite `vulcan-app` transaction that direct `vulcan sync run` uses. Daemon status is reconstructed from retained jobs, journals, and conflict records, never from `cache.db`. The whole-worktree live mode (`sync.worktree = "all"`) and path-scoped mode (`"paths"`), with their hidden live ref, merge policy, structured mergers, whole-tree validation, conflict resolution and proposals, checkpoints, retention, epochs, and semantic history, were removed on 2026-11-24.
- The checked-out branch is the only shared history. Sync never commits worktree edits: people, agents, and Vulcan's auto-commit (which always runs for synced vaults) commit, and sync moves those commits. Uncommitted bytes stay in the device-local safety snapshot and leave the device only when `sync.publish_device_backup = true`.
- Two synchronization postures differ deliberately. Knowledge vaults are Vulcan-managed wikis: staged changes are captured into the safety snapshot through the alternate index, and only in-progress merge/rebase/cherry-pick/revert/bisect state or an unexpected HEAD change pauses a cycle. Files-only directories (10.9) may be arbitrary repositories under active development, so unattended files-only sync treats a staged index, detached HEAD, multiple worktrees, or nested repositories as evidence of a concurrent Git workflow and defers instead of capturing it.
- Shutdown sync is bounded: the daemon gives retained final-sync jobs 30 seconds before cooperative cancellation, and generated service definitions allow 40 seconds before a forced stop (`TimeoutStopSec=40s` for systemd, `ExitTimeOut` 40 for launchd). After the final sync, each service gets 3 seconds to stop and the runtime 2 seconds for blocking work; a service still stuck then (a sync blocked on a hung Git process or lock) is logged as `service_stop_abandoned` and left to end with the process, so a stuck sync no longer turns a graceful stop into a forced one. A forced stop is still safe because journals drive recovery on the next cycle.
- Distribution is archive-first and forge-neutral, with signed update channels, package-manager ownership of package-managed installs, and opt-in unattended update schedules that share the application-layer network/power policy.
- The full operational contracts for all of the above (job ledger, watcher and trigger coordination, companion authentication and protocol, service installation, distribution, ref layout, the branch lane, legacy conflict records, identity trailers, and optional workers) live in [the Git synchronization and daemon architecture specification](./specs/git-sync-architecture.md).
- The planned Phase 17 `vulcan-auth` library owns typed authorization-object parsing, reserved-namespace mutation workflows, attenuation and lineage validation, credential/session secret handling, and audit attribution. It resolves canonical wiki objects plus a transport-authenticated subject into `vulcan-core`'s identity-neutral `PermissionGrant`; cache/query code must not depend on token formats or treat authorization projections as authoritative.

Current migration inventory for the Phase 9.22 cleanup:

- Stays in `vulcan-cli`: `src/commands/`, `bases_tui.rs`, `browse_tui.rs`, `config_tui.rs`, `editor.rs`, `note_picker.rs`, `terminal_markdown.rs`, and other terminal-only presentation code.
- Stays in `vulcan-core`: parser/indexer modules, query/DQL/expression engines, cache schema/migrations, permission models, and shared backend adapters such as the normalized web backend used by multiple surfaces.
- Moves to or lives in `vulcan-app`: reusable plugin/trust/config show-get-set and mutation services, template and note/task orchestration, export packaging workflows, and other synchronous multi-step operations that should be callable from CLI, daemon, MCP, or assistant entrypoints.
- Moves to `vulcan-daemon`: the current interim `serve` transport, background watch/scheduling loops that outlive a single command, chat/platform adapters, and future async API handlers.

Contributor rule: new reusable business logic must not land in `vulcan-cli` unless it is unambiguously CLI- or TUI-only. Treat the size and responsibility spread of `vulcan-cli/src/lib.rs` as a migration target, not the desired steady state.

Phase 9.29 adds a pre-daemon boundary hardening pass. The daemon must be able to depend on shared crates and transport-neutral support modules without importing CLI internals. The cleanup target is:

- `vulcan-core` remains synchronous and owns reusable vault semantics. Parser, cache, config, query/DQL/expression, graph/search/task semantics, permission models, HTML rendering primitives, and rebuildable maintenance operations stay here. Optional vector, web, OAuth, and JavaScript-backed functionality must be behind explicit features or isolated modules so parser/index/query consumers can build without those dependencies.
- `vulcan-app` remains synchronous and owns reusable workflows. It may coordinate file mutation, scan refresh, plugin dispatch, exports, template execution, site generation, task workflows, note workflows, config mutation, custom skill command execution, and trust checks. It must not own terminal state, TUI state, `clap` definitions, editor/browser launching, or stdout/stderr rendering.
- `vulcan-cli` owns the executable command surface: `clap` parsing, shell completions, terminal/TUI/editor integration, human and JSON rendering, top-level dispatch, and CLI-only helpers. It should delegate reusable work to `vulcan-app`/`vulcan-core`.
- MCP support stays inside `vulcan-cli` at the end of Phase 9.29, with transport-neutral catalog, permission filtering, and protocol helpers split internally from the stdio/Streamable HTTP adapters. A dedicated `vulcan-mcp` crate is intentionally deferred until Phase 10's daemon integration proves the exact reuse boundary. Resolved `PermissionGrant` enforcement remains common to CLI, MCP, daemon, and assistant-facing entrypoints; static permission profiles are the current single-subject source and become compatibility/root-issued grants once Phase 17 lands.
- `vulcan-daemon` owns async runtime integration, HTTP/WebSocket routing, multi-vault registry state, background scheduling, and long-lived session state. Core remains synchronous; daemon code wraps blocking shared services at the async boundary.

Public library promise before Phase 10:

- Stable enough for reuse: serializable request/report structs in `vulcan-core` and `vulcan-app`, cache/query/search/graph/task/note/template/export/config services, permission-profile resolution, skill command registry metadata, and permission-aware MCP catalog semantics. Phase 10 daemon REST/API work should depend on `vulcan-core` and `vulcan-app`; MCP transport reuse should either promote the existing split `vulcan-cli::mcp` internals into a small support crate or keep MCP as a CLI-only endpoint until that reuse boundary is proven.
- Internal unless promoted by documentation: individual SQL statements, cache migration internals, CLI renderers, TUI state machines, command parsing structs, and transport session bookkeeping.
- Feature expectations: default builds include the full local CLI experience. Minimal library builds must support parser/index/query/render basics without AI/vector, web fetch/search, OAuth, or JS runtime dependencies. Feature-disabled commands and APIs must fail with explicit diagnostics rather than silent partial behavior.

Current Phase 9.29 feature matrix:

| Feature | Default | Scope |
| --- | --- | --- |
| `vectors` | enabled | `vulcan-core::vector`, vector indexing/repair/duplicates/clustering/related-note APIs, sqlite-vec extension registration, and vector-backed suggestion/search signals. |
| `web` | enabled | `vulcan-core::web`, normalized web search/fetch helpers, HTML main-content extraction, and app-layer web workflows. |
| `oauth` | enabled | Embedded OAuth/IndieAuth issuer/resource-server helpers used by MCP HTTP auth and future server transports. |

The QuickJS runtime (DataviewJS, Templater JS execution, JS runtime helpers, CustomJS, Numerals, and skill commands) is not a feature: it is always compiled in. A `js_runtime` feature gated it until 2026-11-27; it was removed because JavaScript had become integral to the application, the engine adds only about 2 MB, and the repository is `vulcan-core`'s only consumer.

Library consumers that only need parser/index/query/render basics should depend on `vulcan-core` with `default-features = false`. That build excludes `vulcan-embed`, `sqlite-vec`, `reqwest`, `rs-trafilatura`, `jsonwebtoken`, `sha2`, and `base64` from `vulcan-core` unless another crate enables the corresponding feature. The CLI default build enables `vectors`, `web`, and `oauth` for the full local command surface. `vulcan-cli --no-default-features` now preserves the command parser while compiling without those app/core backend features; feature-disabled command groups return explicit diagnostics such as "`web` feature enabled" or "`vectors` feature enabled" instead of silently degrading.

Regression strategy for boundary cleanup:

- Preserve existing CLI JSON snapshots and MCP shape comparisons while moving code.
- Add feature-combination checks for full, no-default-features, JS-disabled, web-disabled, OAuth-disabled, and vector-disabled builds.
- Keep a runnable minimal-library smoke test with `cargo test -p vulcan-core --no-default-features --test minimal_non_ai`; it initializes a vault, scans Markdown, queries indexed notes, and renders HTML without JS, web, OAuth, or vector features.
- Use `scripts/compare_feature_matrix.sh` when changing feature flags or dependencies. It writes default, no-default, and individual optional-feature `cargo tree` outputs plus a short dependency-presence summary under `target/feature-matrix/`.
- Add boundary tests that prevent production CLI code from reintroducing raw SQL, direct HTTP clients, runtime YAML parsing, shared workflow duplication, daemon runtime crates in `vulcan-core`, or MCP transport coupling to CLI rendering.
- Prefer small mechanical module splits with focused unit tests before semantic changes.

### Native capabilities and compatibility adapters

Vulcan treats external applications and Obsidian plugins as interoperability inputs, not product-module boundaries. A plugin may reveal a useful workflow, but the durable implementation should be named and modeled for the user outcome. Exact upstream behavior is a promise only on an explicitly documented compatibility surface.

Use the following layers:

1. **Native capability:** a Vulcan-owned domain model and reusable `vulcan-core`/`vulcan-app` workflow with stable capability-oriented CLI, config, JSON, daemon, MCP, and assistant terminology.
2. **Persisted-format adapter:** parses and preserves externally authored Markdown, frontmatter, markers, or sidecar files. Unsupported or version-dependent input produces diagnostics.
3. **Settings importer:** explicitly translates reviewed external settings into native Vulcan configuration. Import reports retain source and mapping provenance. New adapters are import-only: their source plugin files are never runtime authorities. A closed, pre-existing set of Obsidian core and plugin settings files is still read at runtime as lowest-precedence defaults (§14, *Legacy runtime defaults*); that set is frozen and may only shrink.
4. **Provider or connector adapter:** integrates a replaceable external service behind a Vulcan-owned trait and capability contract.
5. **Compatibility profile:** opts into exact or intentionally divergent upstream semantics where portable interpretation cannot be inferred safely. Profiles are scoped and versioned instead of changing normal vault behavior globally.

Native capabilities may deliberately exceed an upstream plugin: they may support more input forms, providers, authentication sources, batch/query selection, daemon scheduling, agents, or safer transactional workflows. Conversely, editor chrome, accidental implementation quirks, and settings with no meaningful headless equivalent need not be copied. User-facing names should mention an upstream product only when selecting an importer, adapter, or compatibility profile, or when reporting provenance and diagnostics.

Apply this model across the existing application rather than creating isolated plugin replicas:

| Native Vulcan capability | Compatibility inputs and adapters |
| --- | --- |
| Canonical queries, expressions, and saved views | Dataview DQL/inline fields and Obsidian Bases syntax/settings |
| Unified task model and task workflows | Tasks inline syntax/query blocks and TaskNotes file/settings conventions |
| Templates, capture, and programmable automation | Obsidian Templates, Templater, and QuickAdd syntax/settings |
| Boards and generated navigation | Kanban persisted boards and Waypoint/Landmark markers/settings |
| Typed graph relationships | Wikilink Types alias/frontmatter conventions |
| Contact records and interchange | VCF Contacts schemas/settings and vCard adapters |
| Asset localization and maintenance | Local Images Plus settings and compatible path/naming policies |
| Web archival, link enrichment, and language diagnostics | Wayback, Auto Link Title, and LanguageTool providers/settings |

Shared infrastructure should be integrated below those surfaces: query selection, deterministic planning, permission checks, dry-run, atomic mutation, incremental refresh, structured reports, optional commits, and daemon scheduling must not be reimplemented per adapter. New compatibility work should first look for an existing native capability to extend; only a genuinely distinct reusable workflow warrants a new domain and command group.

### Agent Skills and projected skill commands

Vulcan's assistant-facing automation should use Agent Skills-compatible skill directories as the portable packaging layer.

A skill is a directory containing `SKILL.md` plus optional supporting resources such as `scripts/`, `references/`, and `assets/`. Vulcan discovers skills from `.agents/skills/` and configured skill roots. The `SKILL.md` frontmatter uses the official fields (`name`, `description`, `license`, `compatibility`, `allowed-tools`, and `metadata`) for cross-client compatibility.

Vulcan-specific command declarations live under `metadata.vulcan.commands`. Each command is a named executable entrypoint, usually pointing at a file under the skill's `scripts/` directory. Commands declare JSON input and output schemas, sandbox requirements, permission-profile ceilings, secret bindings, pack membership, and exposure policy.

The internal tool registry should treat built-in tools and projected skill commands uniformly. CLI, `describe`, MCP, internal JS APIs, schedulers, and future assistant runtimes should all call the same registry entry. The physical packaging is a skill directory; the callable surface is a projected tool.

This replaces the earlier standalone tool package model. New documentation, scaffolding, and user-facing commands should use skill commands directly.

Design rules:

- Discovery must be static and must not execute command code.
- The vault remains the source of truth for skill package files.
- SQLite may cache discovered skills and command metadata but remains rebuildable.
- Effective authority is the restrictive intersection of caller profile, command profile, sandbox, trust state, and normal Vulcan path/network/execute checks.
- Mutating commands should prefer proposal/dry-run output so Vulcan can preview diffs, checkpoint, approve, and audit side effects.
- Grants should be bound to skill id, command id, script hash, and permission profile so code changes invalidate stale trust.

### 4.1 Publication transform rules

Export, static site generation, and the future web wiki should share one publication model that separates **selection** from **transformation**.

- A publication/export profile query defines the complete document set included in the output.
- Profiles may instead define a shared additive selection plan. Each query or graph clause produces a document set, all clause results are unioned and deduplicated by resolved document identity, and profile-wide exclusions and permission filters always win. Multiple seeds may share one graph clause when their traversal settings match; separate clauses allow each seed or seed group to use its own direction, depth, and filters.
- Graph selection distinguishes `result_query`, which filters reached notes from the output without stopping traversal, from `traverse_query`, which controls whether traversal may continue through a reached note. Seeds have an explicit `include_seeds` policy. Traversal is cycle-safe, deterministic, bounded by a configurable node limit, and records clause/seed/depth provenance for plans and machine-readable export artifacts.
- Graph direction is explicit (`outgoing`, `incoming`, or `both`). Global exclusions and permission boundaries are hard traversal boundaries: selection must neither include nor traverse through excluded or unreadable notes.
- Ordered content-transform rules may add their own `query` or `query_json`, but these queries only select **which already-selected documents** receive that rule's transforms. They must never add documents outside the profile query result.
- The first useful transform families are structural stripping rules such as excluded callout classes and excluded heading sections, metadata stripping rules such as excluded frontmatter keys and excluded inline fields, and ordered literal/regex replacement rules for publication redaction or normalization without mutating the source vault.
- If multiple rules match one document, Vulcan merges them deterministically before reparsing content. Additive exclusions should union together, replacement-style rules should preserve declaration order, and scalar policies should use last-wins semantics.
- Export/render pipelines that consume transformed notes must rebuild derived metadata such as frontmatter JSON, merged properties, resolved links, copied attachments, and inline-expression evaluation from the transformed content so stripped data cannot leak through cached projections.
- Link and asset policies should run after note-level transforms are resolved, so removed sections or metadata cannot leak through backlinks, embeds, or copied attachments.
- External Markdown connectors may add a typed, direction-aware compatibility pass after profile transforms. The Outline boundary strips outbound frontmatter, converts Obsidian callouts to Outline container fences, translates planned document links to durable remote IDs for API publication, and offers opt-in generated-TOC removal. Reversible callout and document-link translations must also be available to inbound routes; irreversible stripping and attachment download/materialization remain explicitly directional.
- Connector-specific unsupported-link fallbacks may expose a typed, synchronous JavaScript callback when declarative policies cannot preserve enough intent. Such callbacks run only for explicitly trusted vaults in a pure resource-bounded runtime with structured input/output, deterministic time/random guards, located failures, and source-path/content-hash provenance in dry-run and apply reports. They must not gain vault, filesystem, network, shell, plugin, or tool APIs, change selection, or read excluded content. Generic audience-filtering transforms remain declarative so redaction and exclusion rules stay statically inspectable.
- The persisted configuration model should stay rule-based. Direct one-off export commands may still offer single-rule sugar, but the export profile CLI should manage ordered persisted rules explicitly.

Static publication surfaces should also share one page/render contract. The site builder establishes reusable structs such as `RenderContext`, `RenderedNote`, `RenderedEmbed`, and `SiteRoute`; later WebUI note pages and wiki mode should extend or consume those contracts rather than inventing a second note-page schema. Route planning, canonical URLs, hover-preview payloads, search documents, and graph assets should stay aligned across static and dynamic surfaces unless a documented runtime requirement forces divergence.

### 4.2 Local information hub and external knowledge routes

Vulcan's integration architecture has five deliberately separate concepts:

1. A **sync backend** replicates the canonical materialized working tree between devices or storage services. It does not translate or select logical documents.
2. An **external document binding** relates one local Markdown note to one remote object. User-authored binding intent may live in versioned frontmatter; query-managed bulk publications may keep mappings solely in durable integration state.
3. A **content route** selects inbound or outbound objects, defines authority and transformation policy, and journals a pull, push, or explicitly reviewed mirror operation through the local vault.
4. A **connector** implements one external system's capabilities: listing, reading, creating, updating, hierarchy, attachments, revisions, archival, link translation, and any version-specific behavior.
5. A **reference source** is a read-only remote collection that is queried, not materialized: a calendar, an address book, or a feed. Its items live only in a derived, device-local replica (§4.6's derived cache profile), never in canonical files.

The required flow is hub-and-spoke:

```text
external system -> materialized Markdown/proxy in the vault -> external system
```

Even when a daemon chains two routes, the inbound operation must finish its atomic local writes and incremental scan before the outbound route plans against that state. There is no direct remote-to-remote relay and no cross-system transaction claim.

External bindings should use immutable remote IDs rather than URLs as identity. A generic frontmatter shape may look like:

```yaml
vulcan:
  bindings:
    - route: team-planning-pad
      remote_id: Fk8S3m2
      remote_type: document
      relation: publication
```

The final schema must be versioned and round-trip safely. Connector-native fields such as HedgeSync's configurable `hedgedoc` property remain readable and preservable through compatibility adapters; migration to the generic shape is explicit. Direction, authority, deletion policy, credentials, scheduling, and transforms belong to route/profile configuration rather than being repeated in every note.

Bindings are canonical only as authored relationship intent. Operational facts such as last pulled revision, last published projection hash, three-way base hash, attachment IDs, cursors, tombstones, and interruption journals live in locked, atomically written `.vulcan/integrations/` state on desktop and equivalent per-vault private state on Android, outside `cache.db`. The cache may project bindings and remote objects into typed graph edges for query and diagnostics, but those rows remain rebuildable from files plus durable integration state.

Publisher-owned remote identities are scoped to the configured publication profile and target container. Selecting the same canonical note through another profile or into another collection allocates a distinct remote identity; reuse across that boundary requires explicit adoption or binding with connector-side ownership validation. A pending create is durable before mutation and becomes an established mapping only after the connector response and target-container readback agree. Proven foreign-container or deleted-ID collisions may rotate an uncommitted identity automatically, while an established mapping whose remote object simply disappears remains a fail-closed conflict.

Reference sources exist because materializing every item of a remote calendar or feed as a note would bury the vault in churn and noise. Querying a remote collection without materializing anything is allowed only under four conditions:

- **Nothing outbound selects from a reference source.** Push routes, publications, exports and site builds select only from vault files, so remote data still never moves remote to remote through Vulcan.
- **Nothing canonical depends on its identity.** A note refers to an item only through a `reference` binding, which names the source and the item's immutable identifier. A vanished item is a diagnostic, not data loss.
- **Materialization is explicit and happens once.** A note comes from an item only when someone acts on it; after that it is ordinary vault content.
- **Results are marked non-reproducible.** They depend on the device and the time of the last refresh. Reindex-idempotency guarantees do not cover them, and snapshot tests, evaluated exports and publication exclude them by default.

Deleting the replica is always safe: the next refresh refetches. Durable facts such as write journals and publication mappings stay in `.vulcan/integrations/` like any other route state. Writes to a remote-authority collection are journaled route actions with conditional requests, not edits of the replica. [The calendars and contacts contract](specs/calendars-and-contacts.md) is the first specialization.

Authority is explicit per route:

- `local` permits the selected local projection to replace drift in managed remote objects.
- `remote` permits the selected remote projection to replace local conflicts.
- `review` preserves unresolved drift and produces an actionable reconciliation artifact.
- Mirror composition requires a durable three-way base and explicit phase ordering; it is never shorthand for last-writer-wins.

Pulls materialize content or proxy notes through normal atomic vault workflows and quarantine removals by default. Pushes update only managed or explicitly bound objects and archive rather than permanently delete by default. Every route supports deterministic planning, structured reports, bounded retries, interruption-safe progress, secret sanitization, and direct CLI execution; the daemon adds schedules, dependencies, cancellation, and event triggers over the same service contracts.

The first implemented route specialization uses `[integrations.routes.<name>]` for Outline and reuses `[publish.outline.profiles.<name>]` for API connection, outgoing selection, and rendering policy. The route adds direction, authority, contained local root, immutable-ID remote subtree selectors, exact document ID/path overrides, move/archive policy, work limits, and interval hints. Direct `integration plan|run|status` operations compose the existing pull and publisher planners, preserve their separate durable mappings, lock concurrent route runs, and checkpoint running/completed/failed outcomes under `.vulcan/integrations/routes/`. Route mappings, pending creates, locks, and checkpoints are device-local operational state while the route definition is shared configuration, so a route must have exactly one applying device. `owner_device` names it: other devices may plan and dry-run, but a live run refuses. Without it, several synced devices would each allocate their own remote identities and publish duplicates. Scheduled daemon routes will reuse the same gate through their target node. Exact existing-note adoption is explicit and never inserts synchronization frontmatter. Outline collection discovery and recoverable lifecycle operations are typed connector workflows; an opted-in publication may create a missing collection and atomically persist its returned immutable UUID before document reconciliation, while existing durable publication state prevents silent collection replacement. `owner_device` may also name a runner, matched against `VULCAN_RUNNER`, so a CI job can own a route or publish profile. A publish profile with `shared_bindings` additionally projects its mappings into a committable, secret-free `.vulcan/bindings/outline/<profile>.json` that every run loads before planning and a successful live run rewrites; the device-local store stays the working copy and journals unfinished creates and archives, which keep the projection from loading until resumed. Generic connector profiles and portable bindings for pull routes remain Phase 15 work.

### 4.3 Delegable capability authorization

Vulcan's multi-user authorization model is capability-first and vault-canonical. Typed wiki objects represent identities, groups, root grants, delegated grants, revocations, policy ceilings, role templates, public credential metadata, and durable audit records. A trusted bootstrap workflow creates the first root grant; after that, holders may issue child grants only when they possess delegation authority, and every child must be a provable attenuation of one parent. A credential that needs authority from several independent parents carries several independently derived grants rather than merging their provenance.

The monotonic attenuation model is inspired by [macaroon caveats and user-derived least-privilege tokens](https://fly.io/blog/macaroons-escalated-quickly/), while deliberately separating authorization semantics from token encoding. Vulcan does not require grant signatures or an external cryptographic trust anchor: direct filesystem or repository control is already outside the web/API authorization boundary and exposes the plaintext vault.

This is a deliberate split between two layers rather than two competing trust models. The device/key registry (`docs/specs/key-management.md`) is signed, linear Git history that answers *which device or signer made a change* and *which keys may be used for what*. Capability grants answer *what a subject may do in this vault* and are ordinary canonical objects validated by attenuation, not by signature. The two meet only at ingress: a governed policy may require that a change to the authorization namespace carries a signature that the registry verifies and maps to a subject whose grants cover the change. A registry signature never confers vault authority on its own, and a valid grant never needs to be signed.

```text
canonical authorization wiki objects
          |
          v
durable user/group capability grants
          |
          v  attenuate only
agent, automation, session, service, and share credentials
          |
          v  resolve for one request
PermissionGrant -> PermissionGuard -> PermissionFilter
```

The resolved `PermissionGrant` remains transport- and identity-neutral. It describes resource-scoped read, write, delete, and refactor authority; capability flags such as Git, index, configuration, execution, shell, and delegation; network-domain restrictions; and runtime resource limits. Existing static permission profiles act as immediately resolved grants for direct CLI, MCP, plugin, and JavaScript contexts. Phase 17 adds identity-aware grant resolution without replacing command checks or query filtering.

Capability attenuation is monotonic:

- action sets may only shrink;
- resource selectors may only stay equal or narrow through intersection;
- expiry may only move earlier and delegation depth may only decrease;
- network domains, runtime limits, audiences, and other constraints may only become more restrictive;
- a holder without explicit delegation authority cannot issue a child grant;
- revoking a grant invalidates every descendant grant and credential derived from it.

**Revocation and offline replicas.** Enforcement is local and eventual. A disconnected daemon or device keeps honouring the last accepted grant graph until an update that contains the revocation is accepted, so revocation latency is bounded by synchronization rather than by wall-clock time. That bound depends on attenuation-only changes being accepted at default Git ingress (see below); a replica whose ingress holds every authorization change would never receive the revocation at all. This is an accepted limitation, not an oversight. Authority that must lapse while a replica is offline has to carry an explicit expiry, which attenuation lets a delegator impose and which every replica enforces with its own clock. Possession-based agent, automation, share, and session credentials should therefore be issued with short expiries; long-lived authority should belong to identities whose revocation can wait for the next sync.

Normal access is expressed through positive authority and default denial, not arbitrarily composable negative ACLs. Canonical policy objects may impose fail-closed, non-delegable ceilings such as disabled identities, forbidden control paths, prohibited network domains, or a read-only vault. Role names such as `owner`, `editor`, and `viewer` are ergonomic templates that issue capability bundles; they are not privileged bypasses. Groups are capability subjects whose current membership is resolved from canonical membership objects.

Authorization objects live under a configured reserved namespace such as `System/Authorization/`. They are first-class wiki content for links, history, queries, and administration views, but they are control-plane objects rather than ordinary notes. Generic note writes, refactors, templates, plugins, sync writes, and agent tools cannot create, change, move, or delete anything in that namespace. The namespace setting itself is security-critical control-plane configuration and receives the same mutation and ingress protection. Dedicated `auth` workflows validate identity-management authority, parent lineage, attenuation, and the resulting complete graph before applying atomic file mutations. Invalid, duplicate, cyclic, or unsupported authorization objects produce diagnostics and fail closed; the SQLite projection remains fully rebuildable from the canonical files.

Only secret or ephemeral authentication material stays outside the wiki: password verifiers, bearer-token hashes, OAuth/PKCE state, sessions, challenges, and rate/use counters. Public credential metadata—subject, audience, grant references, expiry, label, and revocation status—is canonical wiki content. User/group delegation creates a durable child grant through an authenticated workflow and never requires recipients to share an issuer's bearer token. Possession-based credentials are reserved for bounded agent, automation, service, session, and share use, with optional subject/device binding when bearer possession is not an adequate authenticator.

Incoming Git changes are validated in a candidate tree before they replace the live vault. The default integration policy distinguishes attenuating from widening authorization changes:

- **Attenuating changes are accepted by default.** A change that only adds revocation objects, disables identities, or shortens expiries can only remove authority. It is accepted once the complete resulting capability graph validates. A forged revocation can at worst deny service, which fails closed. This is what makes the offline-revocation guarantee above hold under the default policy: without it, a revocation issued on another device would be rejected at ingress and never arrive.
- **Every other change to the reserved namespace or its namespace configuration is held.** That covers new or widened grants, removed revocations or ceilings, identity or group membership changes, and namespace relocation.
- **Holding blocks the whole candidate.** The sync cycle stops before applying it and reports a blocked-ingress state naming the offending paths. Content changes in the same candidate wait too. Applying only the non-authorization paths would produce a local merge that reverts the remote authorization change and then publishes that reversion back to every peer.
- **A held change is resolved explicitly.** Either enable governed ingress (below) or re-author the change locally through the trusted `auth` workflows. An optional governed mode may accept them only after the complete capability graph validates and the change is authenticated by a configured ingress policy: either forge-reported protected-branch and CODEOWNERS approvals, or verified commit signatures mapped to canonical subjects whose authority covers every authorization mutation. Signatures authenticate a Git actor; they do not cryptographically anchor grant files, grant authority by themselves, or substitute for attenuation checks. Direct local Git/filesystem changes remain trusted, while malformed authorization state still fails closed for daemon clients.

Two limits follow from this boundary and must be stated to operators rather than implied:

- **Only managed sync is checked.** Ingress validation covers changes that arrive through Vulcan's managed synchronization. Third-party file sync tools (Syncthing, Obsidian Sync, iCloud, Dropbox, and similar) write straight into the worktree and are indistinguishable from trusted local filesystem control. A deployment that serves the vault to less-trusted subjects must make managed sync the only writer to that worktree.
- **Managed sync authenticates devices, not subjects.** Ordinary content that arrives by Git is accepted as trusted device content, so per-subject write grants constrain daemon, API, and WebUI access but not what an enrolled device pushes. Enforcing subject grants on Git-borne content changes would need governed ingress with signatures mapped to subjects, which is not planned for the first Phase 17 release.

Folder and tag selectors require transition-aware mutation checks. Moving a document, changing a security-relevant tag, or rewriting a selector-bearing object must be authorized against both the old and resulting states so a writer cannot expand their own authority by reclassification. Query, graph, vector, rendering, embed, export, publication, and collaborative-editing paths filter before producing derived output. This protects daemon/API/WebUI and managed-sync access; raw Markdown and authorization objects remain directly visible and editable to trusted principals with filesystem access.

### 4.4 Evidence-preserving Markdown artifact boundary

Document extraction is an upstream producer concern rather than a Vulcan parser backend. The Markdown Artifact Format (MDAF) provides the stable boundary: one primary Markdown document and its assets, normalized source-selector and optional outline sidecars, complete opaque producer renditions, and an activity-level provenance graph travel together as an immutable directory or ZIP artifact. Sources may be PDFs, images, audiovisual media, web content, office documents, structured data, text, compound media, or future formats; Markdown names the normalized output rather than constraining the input. Locators compose ordered intervals, spatial regions, grid ranges, text quotes, standard fragments, and namespaced extensions. Vulcan validates and imports this neutral contract without running extraction or branching on source media types, extractor identities, native block types, page-anchor conventions, or asset filenames.

The normalized core stays deliberately small. UTF-8 Markdown byte spans map to ordered source-coordinate intervals whose unit is an open string, so pages, slides, sheets, frames, timestamps, and source lines share one consumer model. A separately aligned outline remains an alternative authority rather than being silently merged with Markdown headings. Import defaults select a validated aligned outline when it can represent the requested projection and otherwise use Markdown headings with a diagnostic; callers can force either authority, and reports identify the authority actually used. Bounding boxes, tables, confidence payloads, recursive block trees, and other extractor-native evidence remain lossless declared renditions or namespaced extensions until a cross-producer consumer requirement justifies another normalized capability.

Outline routing retains authored Markdown anchors and rejects section boundaries the selected decomposition cannot represent. Coarse source mappings contribute every overlapping output note when resolving references; uniquely placed plain-text references can become links, while ambiguous or protected syntax remains unchanged with diagnostics. Import reports retain validation warnings, use manifest root titles, and flag large unselected root remainders. Book-specific chapter inference belongs in a versioned producer recipe, not the Vulcan parser.

Generated explicit relative links retain their source-directory meaning under
the default shortest resolver. Both indexed and direct resolution handle `./`
and `../` as exact relative paths, without fuzzy filename or alias fallback;
missing paths remain unresolved. This applies to ordinary vault links as well
as imported artifacts and requires no persistent-cache schema change.

Import review reports expose per-note owned source bytes, exact nonoverlapping
coverage, largest-note size, warnings for every note over 50,000 source bytes,
and diagnostic counts. These are reproducible comparison measurements, not a
semantic quality score: topic ownership always requires review. Measurements
exclude generated navigation/frontmatter and do not alter materialization.

Every generated member is attributable to a provenance activity that records its inputs, outputs, direct tools and versions, models and exposed revisions, sanitized output-affecting parameters, and dependencies. Later enrichment creates a self-contained derivative artifact with immutable lineage instead of rewriting or inventing provenance for an existing artifact. On import, the resulting ordinary Markdown tree becomes canonical vault content; MDAF remains an external exchange/evidence artifact, and the rebuildable cache never becomes its authority.

The lightweight `[extraction]` path (7.3) is not a second route to canonical content. It runs one configured command per attachment during scans and keeps only what the command prints, as search chunks and vectors in the rebuildable cache, with a recorded per-file outcome (`attachment_extractions`); the attachment's bytes stay the document. It makes no claim about OCR or layout quality, page citation, PDF/A conformance, or conversion, and a failure is a per-file diagnostic, never a scan error. When text should become notes with source locators and provenance, an MDAF producer and `vulcan artifact import` are the path; large collections and expensive OCR belong to such producers, not to scans. `docs/guide/attachment-extraction.md` states the user-facing claims, the outcome codes, and the current threat behaviour.

### 4.5 Portable Markdown exchange formats

Portable exchange is split by semantic unit instead of forcing documents, evidence artifacts, and complete wikis into one container. TextBundle and its compressed TextPack representation exchange one mutable plain-text document with referenced assets and application-specific metadata. Vulcan preserves unknown metadata on inspection and validation, imports a TextPack into an explicit collision-free vault destination, and exports one canonical Markdown note plus its referenced local assets. TextPack is an interoperability adapter, not an evidence or provenance format; an extraction that must retain source coordinates, native responses, and reproducible transformation history continues to use MDAF.

A Markdown Wiki Package exchanges a snapshot of multiple Markdown notes and assets. Its semantic model is independent of serialization: an unpacked `.wikibundle` directory and a compressed `.wikipack` ZIP expose the same `wiki.json` manifest and member tree and have the same BLAKE3 logical identity. Parsed links, backlinks, properties, FTS rows, embeddings, resolved identities, and other indexes remain derived and are never required exchange state.

MDAF and Wiki Package version 2 share Container Core v1 (`docs/specs/container-core/v1/`). Container Core owns:

- member path and archive-safety rules;
- member declarations with role, media type, size, digest, and producing activity;
- the logical identity, computed over every member including the manifest;
- the declared source table;
- source locators and selectors;
- the provenance activity graph;
- lineage and namespaced extensions.

In code, `vulcan-core::exchange` is the only implementation of these rules, and the MDAF types are aliases of it. The formats differ in who owns the decomposition. An MDAF artifact carries one extracted document, which Vulcan splits into notes on import. A wiki package arrives with its producer-chosen note tree, which Vulcan imports unchanged. Source capture stays source-specific: an MDAF for text-like media, or a producer's native database (such as a game-script snapshot) embedded or declared as a source. Delivery to Vulcan goes through one wiki format.

Wiki Package version 2 requires provenance and may carry a note-to-source map and a Knowledge v1 snapshot (`docs/specs/knowledge/v1/`). The snapshot holds entities and claims with assertion mode, polarity, scope, review status, and evidence locators into declared sources. The source map and snapshot are JSON Lines sidecars with a fixed record order, so that large wikis stay streamable and diffable. Knowledge is the published result of a producer's analysis, not its working ledger: jobs, alternative results, and editorial overlays stay in the producer's mutable state. Producers render entity and claim pages themselves, and the snapshot makes those pages citable and machine-readable.

Imported wiki packages materialize ordinary files below an explicit new vault destination and then rebuild cache state. Notes are copied byte for byte, except that a note with source-map mappings receives a `vulcan.source` frontmatter entry naming the package identity and member, with a mapping count by default. Full spans and locators, in MDAF import's shape, are opt-in: statement-level maps can outweigh the notes and slow every scan, so the package stays the evidence of record. Provenance, knowledge, embedded sources, and extensions are validated and summarized but stay in the external package. Any future knowledge index is derived state that can be rebuilt from the package, never an authority in the cache. Export writes version 2 with a single export activity and excludes `.vulcan/cache.db`, device-local configuration, credentials, Git internals, and undeclared runtime state. Version 1 packages, which hash content members only, remain readable and importable. Snapshot replacement or reconciliation into an existing destination is separate future work and requires explicit base identity and conflict policies; import never silently merges.

SQLite may later serialize the same wiki-package semantic model for offline web, mobile, WASM, or large transactional consumers. Such a database uses its own application ID and schema version, stores authoritative Markdown and asset bytes without lossy normalization, checkpoints transport state into one file, and marks any materialized indexes disposable. It is not a writable Vulcan vault or synchronization protocol. Supporting a directly editable SQLite-backed wiki would require a separately reviewed storage abstraction, revision model, merge semantics, and interoperability story; the rebuildable `.vulcan/cache.db` is never repurposed for it.

### 4.6 Vulcan App data and storage model

The normative Phase 19 implementation target is `docs/specs/vulcan-app/v1/SPEC.md`, with its closed manifest schema, WIT component boundary, identity fixture, and per-example product contracts. The normative companion `docs/specs/vulcan-app/v1/IMPLEMENTATION_CONTRACTS.md` defines signature/migration declarations, API authorization, exact-number transport, document-bound browser channels, canonical SQLite snapshots, and staged delivery; `docs/specs/mdb/IMPLEMENTATION_CONTRACTS.md` defines validation-scope authorization and journaled record writes. This section records the architectural rationale; when prose here is less specific, the versioned specification controls v1 behavior. Changing a frozen v1 requirement requires an explicit specification revision and compatibility review rather than an implementation-local interpretation.

App settings are distinct from instance configuration and application stores. The normative `docs/specs/vulcan-app/v1/SETTINGS.md` contract defines per-app vault-global values in canonical, Git-trackable files and device-local values/overrides outside synchronization. A packaged schema declares each key’s allowed targets; shared values and allowed local overrides resolve over explicit schema defaults with visible provenance. The App API, direct/daemon CLI, and host-rendered configuration TUI share validation and revision-checked mutation workflows. Settings never convey grants or contain secrets.

Vulcan Apps declare logical stores rather than receiving ambient filesystem access or an undifferentiated "SQLite capability." A store declaration separates properties that a storage engine alone cannot decide:

- **engine** — typed key/value or document state, SQLite, mdbase, content-addressed blobs, canonical files/artifacts, live-session state, or a future replicated-store adapter;
- **authority** — temporary, rebuildable derived data, or authoritative user/application data;
- **scope** — one invocation, device, vault, user, or explicitly defined collaborative group;
- **replication** — none, ordinary vault file-tree synchronization, a reviewed changeset/CRDT protocol, or an external service;
- **visibility** — private to one instance, administratively inspectable, or ordinary vault-visible content;
- **retention** — disposable, uninstall-preserved, explicitly archived, or explicitly deleted; and
- **schema and limits** — independently versioned schema, migration policy, quota, object/row/result ceilings, and backup/export behavior.

The manifest gives each store a stable package-local ID and declares the maximum profile it can request. An app instance binds that store to a concrete vault collection, artifact, or host-owned private allocation and may only narrow the declaration. Capabilities authorize operations on the bound logical store; they do not reveal its host path or permit the app to relabel canonical data as cache. Storage classification, replication, network access, background execution, and access to other vault objects remain separately reviewable authority.

Convenience profiles should cover the common combinations without collapsing the underlying axes:

| Profile | Authority and scope | Replication | Intended use |
| --- | --- | --- | --- |
| temporary | disposable invocation/session data | none | uploads and intermediate computation |
| derived cache | rebuildable device or vault-local data | none | parsed feeds, thumbnails, indexes, and downloaded renditions |
| device-local state | authoritative only for that device/instance | none | read positions, UI state, local queues, and preferences |
| vault-native collection | authoritative ordinary Markdown/mdbase data | file-tree/Git | tasks, contacts, agendas, saved entries, and interoperable records |
| canonical artifact | authoritative user-owned file such as SQLite or media | file-tree/Git as an atomic artifact in v1 | specialized transactional or binary documents |
| replicated structured dataset | authoritative logical dataset with multiple replicas | an explicit adapter/protocol | offline multi-writer application data |

The convenience profile is not the persisted file format. In particular, authoritative shared state and a fast local query representation may deliberately differ. A replicated or event-sourced store identifies its accepted canonical frontier from synchronized immutable files, then maintains a host-owned local materialization for reads, indexes, and transactions. That materialization is derived even when the logical dataset is authoritative: it is safe to discard only because the accepted snapshot/checkpoint plus retained operations can reconstruct it. Its cache key includes the store identity, canonical frontier, schema version, adapter version, reducer/projection identity, and relevant configuration. Vulcan validates and advances it incrementally when possible and rebuilds it when any key or integrity witness changes. Apps never mark an unreconstructable database authoritative merely by calling it a cache.

Planned canonical persistence shapes beyond stable App v1 are:

| Shape | Canonical synchronized representation | Local materialization | Best fit | Merge model |
| --- | --- | --- | --- | --- |
| vault collection | Markdown/mdbase records plus schemas/contracts | rebuildable shared SQLite indexes | human-readable, linkable wiki knowledge | file and record-aware three-way merge |
| atomic artifact | one closed SQLite database, media object, or other complete file | optional read snapshot/index | specialized single-writer or explicitly serialized data | byte identity or required review |
| immutable event set | versioned manifest plus immutable stable-ID events, optional packs, and checkpoints | reducer-specific KV/SQLite projection at an exact frontier | audit trails, workflows, activity/history, event-sourced domains | path union or validated stable-ID set union |
| replicated relational change set | versioned schema/checkpoint identity plus immutable replica/sequence change batches | SQLite/cr-sqlite or another reviewed replica adapter | relational queries and offline multi-master updates | validated batch-set union, then deterministic adapter application |
| Automerge document | one pinned Automerge state/change-set representation per bounded logical document | loaded Automerge state plus optional app query projection | small document-shaped maps/lists/text needing offline concurrent edits | Automerge state join plus canonical serialization |
| content-addressed blob set | immutable digest-named objects plus typed references | local deduplicated blob cache | media and large opaque values | identity/path union; collisions are corruption |
| live session | daemon-owned expiring state and optional recovery checkpoints | in-memory/session database | presence, cursors, queues, timers | protocol convergence, not file-tree merge |

Canonical special-format stores live in a host-managed, vault-contained data allocation bound to the instance and store. They participate in history, backup, permission inspection, and Phase 12 file-tree synchronization, while note scanning, Obsidian presentation, and ordinary publication exclude them unless an explicit adapter projects user-visible content. Private device stores and derived materializations remain in excluded host-owned allocations. The concrete canonical root and filename extensions are part of each future format specification, not conventions an app may invent; this avoids generic extension claims and lets sync select mergers from trusted store bindings rather than attacker-controlled filenames.

#### Private local stores

Typed transactional key/value or document state is the default private-state API for small values; Vulcan may implement it with SQLite without making that choice part of the app contract. Apps with substantial relational, query, or cache workloads may request a private SQLite store. On ordinary desktop/direct-mode vaults, host-owned allocations may live beneath `.vulcan/apps/<instance-id>/cache/` and `.vulcan/apps/<instance-id>/state/`; platform adapters may relocate them. Those paths are gitignored, excluded from vault scanning and file-tree synchronization, and never exposed as writable paths to app code. Temporary databases use operating-system temporary storage instead.

Cache clearing may remove only stores declared rebuildable. Durable local state survives cache rebuild and package uninstall by default and has explicit inspect, export, reset, and delete workflows. Secrets never share these databases and continue to use opaque Phase 17 secret handles.

The host owns SQLite connections, transactions, WAL/SHM cleanup, quotas, backup, integrity checks, and schema migration journals. It forbids arbitrary `ATTACH` paths, extension loading, host-path VFS access, and unsafe pragmas; applies statement, row, byte, page, time, and result limits; and exposes parameterized, transport-neutral operations to QuickJS, server WASM, CLI entrypoints, and the browser bridge. A package cannot supply a native SQLite extension merely by requesting a store.

#### Host operational state

Vulcan's own operational state (registries, journals, trust lists, credentials, daemon and sync bookkeeping, integration mappings) lives outside the vault and outside the rebuildable cache. Its storage shape follows how the data behaves, not which component owns it:

- **Small bounded records** — one writer, read and written whole, with a fixed size ceiling — are individual JSON files written through `vulcan_core::durable`. Every write is a temporary file renamed over the target; authoritative records sync the file and its directory before returning, all files are owner-only on Unix, symlinks are refused, and reads are bounded. Only rebuildable or informative state such as status reports may opt into best-effort durability.
- **Collections that grow with the vault, its history, or time**, state that needs atomic updates across several records, and state that is looked up by key are a per-component SQLite store (`keyed_state` in `vulcan-app`): one row per entity, writes limited to the rows that changed, uniqueness enforced by constraints. Outline publish and pull mappings, the merge-validation cache, the daemon job ledger, and remote MCP connection grants and refresh-token families use this shape.
- **Large immutable content** (pull base snapshots, conflict evidence) stays in content-addressed files referenced by hash rather than inside a database.
- Human-edited configuration remains TOML.

Stores are grouped by scope and sensitivity rather than merged into one database per vault or daemon: per-device daemon state, vault state, and a repository's sync caches live with what they describe; owner-only authorization state is not mixed with ordinary bookkeeping; and each component versions its own schema, so corruption or a failed migration stays contained and a quiescent component's files can be copied safely. Components whose records must change together share a store: remote MCP connection grants, refresh-token families, and the dynamic client registrations they refer to are one store, so registration can drop clients no grant uses. Because `keyed_state` already separates records into namespaces, two stores can later be merged by importing one into the other. A cost that grows with vault size or history on every operation (whole-file rewrites, per-commit or per-entry processes) is treated as a defect.

#### Vault-native and canonical stores

For the App/script typed-collection backend, the design is one mdbase persisted collection model, one Vulcan execution and mutation engine, and multiple frontends. mdbase type/schema/contract declarations compile with Markdown records into Vulcan's rebuildable SQLite representation; this is a derived execution representation, not a second maintained collection format. Common canonical mdbase and explicitly collection-bound native queries receive equivalent SQL/index optimization through a shared physical planner, with residual CEL where needed. Apps, scripts, and generic managed collection edits share mdbase rule enforcement and Vulcan's revision-checked journaled write path. Explicit raw repair remains separate from validated writes, and external edits remain diagnosable source changes. These integration guarantees are implementation targets; current ordinary note queries retain their existing semantics and plain Markdown vaults do not require mdbase.

mdbase is the preferred structured store when records are wiki knowledge: users should be able to read and edit them without the app, other tools should be able to query or link them, and ordinary Git/file-tree synchronization should carry them. Apps access collections through Vulcan's typed mdbase/query/mutation contracts, including validation, optimistic concurrency, permission filtering, lifecycle rules, and events, rather than through raw paths. Native record-write/lifecycle features remain separate from pinned upstream profile claims. Plans bind control/schema and membership dependencies as well as record revisions; scope-wide validation requires visibility over its dependency scope. Cooperating Vulcan readers/writers recover journaled batches before exposing results; external editors remain outside that isolation boundary. Portable mdbase data contracts allow several apps to consume the same record semantics without one app claiming ownership. High-frequency UI state, caches, presence, queues, and very large append-heavy datasets should not be forced into Markdown.

A canonical SQLite database is different from a private local SQLite store. It is an explicit user-owned vault artifact, remains outside the immutable `.vapp`, participates in history, backup, export, permissions, and file-tree synchronization, and survives app removal. Vulcan serializes local writers and captures a complete atomic artifact boundary. Version 1 treats concurrent cross-device changes as inspectable required-review conflicts rather than pretending Git can merge database pages.

Content-addressed blob stores provide a separate primitive for media, generated previews, models, feed enclosures, and processor output. Each blob is addressed by a domain-separated BLAKE3 identity and receives explicit derived-local or canonical retention. A daemon-owned expiring live-session store covers presence, raised hands, speaker queues, timers, cursors, and similar reconnectable collaboration state that is neither durable wiki knowledge nor database replication.

The [MDB performance and native integration contract](specs/mdb/PERFORMANCE_AND_NATIVE_INTEGRATION.md) defines focused native execution beneath the portable mdbase model for both Apps and standalone scripts. Its warm indexed metadata-query target is p95 below 50 ms and p99 below 100 ms at the local host boundary, with direct-CLI, freshness, scale, and correctness gates specified separately. Native integration reuses shared core/app services and the existing query representation; it does not introduce a second collection format or assume limited future mdbase adoption. First-party App-backend readiness requires these gates, while direct CLI/script work remains independent of the full App platform.

#### Replicated structured datasets

Replication is a policy over an authoritative logical dataset, not an incidental property of choosing SQLite. The public contract should be a Vulcan-owned `ReplicatedStore`-style capability with explicit stable row/object identity, deletion, ordering, conflict, schema migration, snapshot, compaction, membership, and evidence semantics. Concrete engines remain replaceable adapters. Replica identity, acknowledgements, checkpoints, recovery journals, and facts needed to resume or explain synchronization are durable state outside `cache.db`; shared authoritative state must not exist only under the gitignored local app directory.

Three distinct formats sit behind that general contract and must not be collapsed into “a synced database”:

- An **immutable event set** stores application/domain facts with stable event identity, schema, causal or actor/sequence metadata, payload digest, and optional signature. One event per immutable path is the safest Git representation; bounded canonical packs reduce small-file overhead. Reducers and projections run only after sync accepts the canonical files, never inside a merge driver. Concurrent set union guarantees retention of events, not correctness of arbitrary business semantics: a format must declare whether concurrent events commute, have causal prerequisites, or require an application-visible semantic conflict.
- A **replicated relational change set** stores adapter changes rather than mutable database pages. Immutable batches bind replica, sequence/range, schema, source checkpoint/frontier, payload digest, and adapter format. A local database applies newly accepted batches transactionally and records its exact frontier. Canonical checkpoints bound bootstrap and replay; deleting history before every required replica or retention policy acknowledges that checkpoint is explicit compaction, not ordinary garbage collection.
- An **Automerge document store** holds bounded application documents whose maps, lists, text, and scalar changes benefit from CRDT semantics without a relational engine or application-defined event reducer. It is separate from Phase 14's device-local editor crash recovery. A canonical profile requires a pinned Automerge format, actor/identity policy, schema envelope, size/change-count limits, attachment references, compaction/history policy, and deterministic serialization or content identity. One large document must not become the default container for unrelated application records.

Event and changeset formats may share an outer immutable-record envelope and storage/packing machinery, but their semantics differ: event reducers interpret domain facts, while database adapters apply typed row changes. Automerge changes retain their library-defined causal semantics. Each store exposes accepted frontier, materialization frontier, lag, rebuild/repair status, retained bytes, and compaction eligibility through common administration reports. A checkpoint is merely an acceleration artifact while older canonical operations remain; it becomes authoritative only through an explicit, journaled compaction plan that proves the declared recovery and offline-replica horizon remains satisfied.

The [SQLite Session extension](https://www.sqlite.org/sessionintro.html) is a candidate adapter for capturing, combining, inverting, inspecting, and applying row changes. It is not by itself a conflict-free multi-master protocol: peers require compatible schemas and starting state, conflict handling remains application/protocol policy, participating tables need declared primary keys, null primary-key rows are ignored, and virtual tables are not captured. A Git transport should therefore store immutable actor/sequence-named change records plus schema and checkpoint identities rather than repeatedly rewriting one database or change file. Binary changesets may be structurally Git-friendly through append-only paths and Vulcan inspection without claiming useful textual diffs or canonical byte ordering.

[cr-sqlite](https://github.com/vlcn-io/cr-sqlite) is a candidate multi-writer adapter when its CRDT semantics match the application model. Convergence alone is not intent preservation: table-set deletion behavior, last-write-wins fields, counters, ordering, uniqueness, foreign-key invariants, and schema evolution require explicit reviewed choices. Vulcan may later ship a pinned, statically linked adapter; third-party packages never load arbitrary native extensions, supply executable merge code during sync, or obtain a raw replication channel implicitly.

The first replicated-store milestone is an investigation and conformance harness, not a compatibility promise. It must compare SQLite Sessions, cr-sqlite, and a possible service-backed adapter against offline writes, deterministic replay, conflicts, malicious changes, interrupted application, schema upgrades, compaction, permission-filtered replication, backup/restore, Git transport, and cross-platform/runtime requirements. Until one profile passes those gates, private SQLite stays unsynchronized and canonical SQLite stays an atomic conflict-reviewed artifact.

### 4.7 Managed directories and selective materialization

> **On hold (2026-11-17).** This section's "no second daemon or separate product" stance is being revised: geth (the Data Platform) is to own vaults, replication, identity, access control and large-collection storage, with Vulcan as the knowledge layer over a directory of files and its storage contract unchanged (Grimoire `wiki/Architecture/Content Store Research/Sync Study 2026-11-17.md` and Data Platform Decisions of 2026-11-17, decisions 7 and 8). The shipped `knowledge` and `files-only` profiles stay; selective materialization (12.20) is on hold.

Roadmap 10.9 ships device-local `knowledge` and `files-only` profiles for registered directories: knowledge remains the backward-compatible default, while files-only sync skips Markdown indexing and knowledge-specific validation/workers. The registry records a versioned capability contract and a separate full-tree materialization policy; directories may be registered without Git synchronization. Selective materialization remains planned under 12.20. A managed vault is a local directory with explicit capabilities and policies; Git synchronization and Markdown knowledge services are independently optional. Preserve unregistered direct CLI operation. Files-only management must not initialize a note index, invoke knowledge-specific validation, or enable scripts or agent workers merely because files have recognizable extensions.

Maintain three ownership boundaries: `vulcan-daemon` owns registration, observation, scheduling, and service lifecycle; dependency-light synchronous `vulcan-sync` owns file-tree capture, reconciliation, transport, and recovery; `vulcan-app` composes finite workflows and optional `vulcan-core` content services. Shared content-aware merge policy remains deterministic across devices; choosing a local profile must not silently change accepted merge semantics. No second daemon, mandatory plugin framework, or separate product is required.

Sparse checkout selects working-tree paths, partial clone selects downloaded Git objects, shallow history limits ancestry, and LFS selection controls separate large-file payloads. Keep these independent in typed policy and capability reporting. Device-local selection, offline pins, download budgets, and eviction preferences must not travel as another device's desired state. Shared repository policy still governs canonical content, attributes, merge rules, and required control metadata. Until each combination passes conformance, detect it and refuse unsafe mutation with actionable diagnostics.

Capture overlays verified local changes on a known complete logical tree while preserving excluded entries. Worktree application verifies the exact selected projection and policy generation under the same transaction lock; changing selection, hydrating content, or evicting a local copy never implies canonical deletion. Preserve dirty/unpublished bytes, normal-index state, untracked collisions, and recovery evidence across interruption. Missing promised objects, intentionally absent paths, unhydrated LFS pointers, actual deletions, and corruption require distinct handling.

Enforce network and resource policy at Git/helper invocation boundaries, including implicit lazy fetches and LFS smudge operations. Status and doctor remain offline; previews report required downloads without performing them. Fetch only needed objects within explicit limits for mutation or conflict resolution, and stop recoverably when required evidence is unavailable. Streaming and bounded concurrency are required for media payloads; resource-limit failures must not fall back to full downloads. Keep metadata convergence, selected-content availability, pending publication, and offline readiness separate in reports.

Knowledge services operate on a coherent selected subset. Link diagnostics, search, exports, and publication must distinguish unavailable content from missing content and report coverage; operations requiring omitted bytes need an explicit materialization step. This does not make `vulcan-core` remote-aware or require virtual filesystems. External document routes still pass through inspected local content rather than relaying between remotes.

File-tree synchronization is distinct from development-branch management and complete backup. Unattended files-only synchronization conservatively rejects detached HEAD, staged changes, multiple worktrees, in-progress Git operations, and nested repositories; it rechecks the selected branch before applying changes. External Git clients do not share Vulcan's lock, so active development checkouts with concurrent Git activity remain unsupported. Complete backup requires explicit ref/history/LFS retention and restore verification; metadata convergence alone is not a backup guarantee. Initial scope is files-only directories, sparse correctness, selective LFS, then blob-filtered partial clone; shallow ancestry support is separately gated.

Upstream semantic references: [Git sparse checkout](https://git-scm.com/docs/sparse-checkout), [partial clone](https://git-scm.com/docs/partial-clone), and [Git LFS fetch](https://github.com/git-lfs/git-lfs/blob/main/docs/man/git-lfs-fetch.adoc). Pin tested Git/LFS versions and server capabilities when implementing the conformance matrix rather than inferring compatibility from these documents alone.

### 4.8 Vault-owned scheduled execution

Vault-owned scheduled execution is specified in [the scheduling contract](specs/scheduled-execution.md)
and Roadmap 10.8. Canonical definitions select jobs, enabled state, and target nodes; the daemon
live-reloads them without a second local schedule switch. Device configuration owns identity,
credentials, permission ceilings, and optional admin-signature enforcement. One bounded scheduler
invokes finite workflows; no distributed claims, coordinator, or automatic failover is planned.
Repository-trust and trusted-commit policies share immutable execution identity and existing sandbox
checks. Static allowed signers ship first; scoped accepted-registry authority and multiple isolated
in-vault sigchains extend Phase 12.17 later. Execution trust never comes from merely syncing a key
file. RSS imports retain portable canonical bindings so node handoff does not lose article identity;
offline reassignment/revocation is eventual, and overlap remains recoverable rather than exactly once.

### 4.9 Terminal editor integration

Terminal editors become a first-class way to work in a vault through the Language Server Protocol,
specified in [the editor integration contract](specs/editor-integration.md) and Roadmap 9.40. One
editor-neutral server covers Neovim, Vim, Helix, Emacs, and Zed, instead of a per-editor plugin
that would have to reimplement link resolution.

- **Placement.** `vulcan lsp` lives in a new `vulcan-lsp` crate, the only crate that depends on
  LSP types. Reusable editor services (completion candidates, overlay diagnostics, navigation, and
  edit planning) live in a transport-neutral `vulcan-app::editor` module that the Phase 14 WebUI
  editor and MCP completion can reuse. Byte/position conversion and "element at offset" lookup live
  in `vulcan-core`. The CLI only adds the subcommand.
- **Runtime.** The server is synchronous (`lsp-server`, no Tokio) and client-owned like MCP stdio:
  it works without the daemon and does not depend on unified hosting. Readers share one retained
  `NoteStoreSession`; a single writer thread owns the write lock, so a CLI mutation never stalls
  completion.
- **Overlay.** Unsaved buffer text is parsed in memory for outline, diagnostics, and its own links.
  Cross-document facts (identities, backlinks, catalogs) come from the cache, with open buffers'
  identities replaced by their overlays so links to unsaved new notes resolve. Buffer text is never
  written to the cache; scans only read saved bytes.
- **Mutations.** Each file in a plan is handled by whether it is open in the editor: open files get
  versioned `TextDocumentEdit`s, closed files get the journaled preimage-checked batch. The disk side
  runs first, then the editor edit, and an editor rejection triggers a compensating inverse batch
  that leaves later external edits alone. Plans come from disk; open buffers with unsaved changes
  get edits recomputed from their own text. Vulcan moves closed notes itself in the journaled batch; a moved note
  that is open is renamed by the editor (`RenameFile` in the same edit, the only standard way to
  re-point its buffer) and indexed with a rename hint.
- **Freshness.** Saves trigger targeted scans. One LSP process per vault holds an advisory watch
  lease and runs the watcher; other processes poll the store clock, and no process watches when a
  daemon owns the vault.
- **Safety.** DataviewJS rendering is off unless device-local configuration enables it, so opening
  an untrusted vault in an editor executes no code. Permission profiles apply to every workflow, and
  the LSP never auto-commits unless asked.
- **Scope.** The plugin layer (`vulcan.nvim`) carries no vault semantics: pickers, periodic notes,
  capture, TUI launchers, and rendered query blocks call the server or `--output json`. Bases,
  queries, and search are not mirrored over LSP. Graph views remain Phase 13.3 WebUI work and
  canvas editing remains Phase 18.

## 5. Data model overview

The implementation should use stable internal identifiers rather than paths as primary keys. Paths move; identities should survive moves.

Identity is preserved at the cache level in two ways. Vulcan's own moves pass an explicit old-path → new-path hint to the incremental scan, so the document keeps its identity even when the move also rewrote the note's own links. Moves made by other tools are matched by content: a new file takes over a deleted document's identity only when their content hash and extension match exactly one deleted document and exactly one new file. Duplicate or empty files never share an identity by guesswork. A preserved identity keeps dependent rows (chunks and their vectors, clusters, and suggestion state) instead of cascading them away. A full rebuild still allocates fresh identifiers, so anything that must survive a rebuild cannot rely on cache IDs alone (see §17b, *Graph intelligence surfaces*).

Recommended logical entities:

- `documents`: one row per note or relevant vault file.
- `chunks`: semantic subdivisions of notes for search and embeddings.
- `links`: raw link occurrences plus resolved targets.
- `headings` and `block_refs`: explicit subtargets.
- `aliases` and `tags`: query- and resolution-friendly projections.
- `properties`: canonical property blobs plus relational projections.
- `bases`: parsed `.base` files and derived query plans or diagnostics.
- `diagnostics`: unresolved links, parse errors, type mismatches, unsupported syntax.
- `vectors`: chunk embeddings keyed by chunk identity and model identity.
- `canvas_nodes` and `canvas_edges`: structured data from `.canvas` files (JSON Canvas format). Canvas files are a distinct document type — they are JSON, not Markdown. Text node content is chunked and indexed in FTS5; file node references create link edges in the vault graph. See §5.1 and Roadmap Phase 18.
- `excalidraw_drawings` and `excalidraw_elements`: Excalidraw drawings (`.excalidraw` files and `.excalidraw.md` notes) and their live elements. See §5.1 and Roadmap 18.8.
- `list_items`: all list items (task and non-task) extracted from note body text, with text, line number, nesting, section context, block ID, and where Obsidian places the item (the line its list starts on and its UTF-16 position, computed from the source at scan time so `file.lists` never re-reads the note; rows from before schema 41 hold NULL there and fall back to reading it). Tasks are a subset (`is_task = true`). Required for Dataview's `file.lists` metadata. See §12b and Roadmap Phase 9.8.
- `percent_comment_lines`: the lines of each note containing `%%`, so generated navigation (Waypoint and Landmark markers, in any configured spelling) is found without reading every note. See Roadmap OBS.3.
- `tasks`: structured task items (`- [ ]`, `- [x]`, etc.) referencing `list_items`, with status char and task-specific computed fields (`checked`, `completed`, `fullyCompleted`). See §12b and Roadmap Phase 9.8.
- `task_properties`: inline fields extracted from within task text (e.g., `[due:: 2026-04-01]`), plus Tasks plugin emoji shorthand fields. See §12b and Roadmap Phase 9.8.
- `kanban_boards`: Kanban board metadata extracted from board files (detected via `kanban-plugin` frontmatter). Stores board → column → card hierarchy, card metadata (dates, tags, links), and board configuration. See Roadmap Phase 9.11.
- `tasknotes_tasks`: TaskNotes task file metadata — indexed columns for status, priority, due, scheduled, project, context, and custom user fields. Task files are standard `documents` rows; this table adds structured query access to their rich frontmatter. See Roadmap Phase 9.15.
- `authorization_objects`, `grant_lineage`, and `effective_grants`: rebuildable Phase 17 projections of canonical identity, group, grant, revocation, policy, credential-metadata, and audit objects under the reserved authorization namespace. Secret verifiers, sessions, OAuth state, and runtime counters never enter these cache tables.
- `external_bindings` and `external_objects`: rebuildable projections of authored frontmatter bindings and durable route mappings, including connector/profile, remote object kind/identity, relationship, local source, and diagnostic state. Operational revisions, secrets, tombstones, and journals do not belong in these cache tables.

Every entity should carry enough provenance to support incremental repair: source document id, content hash, parser version, and extraction version where relevant.

### 5.1 Canvas file support (Roadmap Phase 18)

Obsidian's JSON Canvas format (`.canvas`) stores visual spatial layouts of text, file references, external links, and groups connected by edges. Vulcan treats canvas files as a distinct document type with dedicated cache tables (`canvas_nodes`, `canvas_edges`), rather than forcing them through the Markdown parsing pipeline.

Key design points:

- **Text nodes are searchable.** Each text node becomes a search chunk with `chunk_strategy = "canvas_text"`, heading path set to the canvas filename and optional group label. This means `vulcan search` finds content inside canvases.
- **File nodes create graph edges.** A canvas file node referencing a vault note is stored as a link (type `canvas_file_ref`) in the existing `links` table. This integrates canvases into backlinks, graph analytics, and doctor validation.
- **Links in text nodes are links.** A text node's Markdown is parsed like a note's: its wikilinks, embeds and Markdown links are stored in `links` with their byte offset where the JSON string writes them (escapes counted), so backlinks, graph, doctor and move rewriting treat them as they treat a note's.
- **Canvas-internal edges are canvas-scoped.** Edges between canvas nodes are stored in `canvas_edges` but do not participate in the vault-level knowledge graph. They are a layout concern, not a semantic link.
- **Move/rename rewriting applies.** When a note referenced by a canvas file node is moved, the rewrite engine updates the canvas JSON `file` field, matching the existing wikilink rewrite mechanism.

See `references/obsidian-skills/skills/json-canvas/SKILL.md` for the JSON Canvas spec and `docs/ROADMAP.md` Phase 18 for the full implementation plan.

**Excalidraw drawings (Roadmap 18.8).** Drawings come in two forms. A `.excalidraw` file is the scene as JSON and is its own document kind, like a canvas. A `.excalidraw.md` note (or any note with the plugin's `excalidraw-plugin` frontmatter key) stays a note, with frontmatter, tags, and the links and text of its visible sections, and its `## Drawing` block (` ```json `, or LZ-String base64 in ` ```compressed-json `, decoded in-tree by `vulcan-core::lz_string`) is parsed in addition. `excalidraw_drawings` records each drawing's format or why it could not be read (also a `parse_error` diagnostic); `excalidraw_elements` holds its live elements in scene order (deleted ones dropped): type, geometry, text, link, image file id and the `## Embedded Files` link for it, frame, and arrow bindings. Text elements and frame names become `excalidraw_text` chunks, except in a note whose `## Text Elements` section is visible and so already searched. Element links and embedded images become ordinary links (wikilinks resolve as in notes), skipping targets the note's own sections already link, so a drawing's references reach backlinks, the graph, and doctor without duplicates. A `.excalidraw` file is a graph node as a canvas is (hubs, paths, backlinks whose context names the drawing, `excalidraw_count` in graph analytics) but not a note: note listings, and so the browse TUI and the web explorer, leave it out.

## 6. Incremental indexing and correctness

Do not rely on modification time alone. Use `mtime` and size as a cheap first-pass filter, but maintain content hashes for verification, periodic audits, and rebuild decisions.

Important rules:

- The watcher accelerates freshness but is not the sole correctness mechanism.
- Treat replace-on-save and write-in-place editors as normal; different tools save files differently.
- On startup, reconcile the watcher state against a real directory scan.
- Keep a `parser_version` and `schema_version` in the database so that code changes can trigger targeted rebuilds.
- Build idempotent indexing passes: reprocessing the same file should converge to the same state.

If a file changes:

1. Re-read the raw source.
2. Re-parse frontmatter and body.
3. Recompute headings, blocks, links, aliases, tags, and chunks.
4. Re-resolve graph edges that touch this document.
5. Refresh FTS and embeddings only for changed chunks.

## 7. Chunking strategy

Chunks are the unit of granularity for FTS indexing, embedding, and similarity search. The chunking strategy affects retrieval quality, embedding cost, and cache invalidation granularity, so it should be configurable per vault while shipping with sensible defaults.

### Default chunking rules

The default chunker should produce heading-aware, paragraph-respecting chunks:

1. Split at heading boundaries (any level). Each heading starts a new chunk. The heading text is included as the first line of its chunk.
2. Within a heading section, split at paragraph boundaries if the section exceeds a target size (default: 4000 characters, configurable).
3. Never split mid-paragraph, mid-list-item, mid-blockquote, or mid-code-block. If a single block exceeds the target size, keep it as one oversized chunk rather than breaking semantic units. Because an oversized chunk can exceed an embedding model's input limit, the vector indexer embeds at most an estimated `max_input_tokens` of it (four alphabetic characters, or one dense-script character, per token) and counts the chunk in the report's `truncated` field; FTS still indexes the full text.
4. Frontmatter is not a chunk. Properties are indexed separately.
5. Each chunk carries contextual metadata: source document id, heading path (e.g., `["Section 1", "Subsection A"]`), chunk sequence index within the document, byte offset range in the source file, and content hash.

### Configurable chunking

Support vault-level chunking configuration (e.g., in a config file or CLI flags) with at least these knobs:

- **Target chunk size** in characters. Default: 4000 (≈ 1000 tokens at the 4-characters-per-token estimate).
- **Overlap** (number of characters to repeat from the preceding chunk). Default: 0. Overlapping chunks can improve retrieval recall at the cost of increased embedding volume.
- **Strategy selector**: `heading` (default, heading-aware splitting), `fixed` (fixed-size window with optional overlap, ignoring structure), or `paragraph` (one chunk per paragraph, no merging).

Additional strategies can be added later without schema changes as long as the `chunks` table records which strategy and version produced each chunk.

### Stability and invalidation

Chunking must be deterministic: the same file content with the same chunking config must always produce the same chunks. This is required so that content-hash comparisons can skip re-embedding unchanged chunks. When the chunking strategy or its parameters change, all chunks for affected documents must be invalidated and regenerated.

## 8. Link semantics and move-safe rewrites

Link correctness is one of the highest-risk areas. Store both raw syntax and resolved meaning.

For every link occurrence, persist at least:

- source document id
- raw link text
- link kind (wikilink, Markdown link, embed)
- display text, if any
- target path candidate
- target heading or block subpath
- resolved target document id, if resolution succeeded
- origin context (body text, property value, frontmatter field, etc.)

This is necessary because safe rewrites during file moves depend on resolved target identity, not naive string substitution. The implementation must also account for aliases, headings, and block references. Obsidian’s internal link model supports alternative note names through aliases and subtargets such as headings and block references.[5]

### Markdown parsing and live patching strategy

For the Rust implementation, prefer `pulldown-cmark` as the canonical parser for indexing and rewrite operations. Current `pulldown-cmark` (0.13.1) explicitly supports Obsidian-style wikilinks, supports GFM blockquote tags such as `[!NOTE]`, and exposes `into_offset_iter()` so the parser can return source byte ranges together with events.[13]

Those source ranges are the key reason to prefer it as the core parser for a CLI that needs safe rewrites. The rewrite engine should operate on semantic token spans rather than regex replacement or full document re-rendering.

Enable the following `pulldown-cmark` options:

- `ENABLE_WIKILINKS` — wikilinks (`[[target]]`, `[[target|display]]`)
- `ENABLE_GFM` — tables, strikethrough, task lists
- `ENABLE_MATH` — inline (`$...$`) and display (`$$...$$`) math, preventing misparsing of `$` as regular text
- `ENABLE_FOOTNOTES` — footnotes can contain links that must be tracked in the graph
- `ENABLE_YAML_STYLE_METADATA_BLOCKS` — emits a `MetadataBlock` event for frontmatter, avoiding the need to pre-strip `---` delimiters before parsing

pulldown-cmark emits wikilinks as `Tag::Link` or `Tag::Image` events with `LinkType::WikiLink { has_pothole: bool }`, where `has_pothole` indicates whether pipe syntax was used. Heading subpaths (`#heading`), block references (`#^block-id`), and note-vs-image embed classification are not handled natively and must be addressed by a supplementary Obsidian semantic pass. See `docs/investigations/pulldown_cmark_wikilinks.md` for the full gap analysis.

### Parser pipeline architecture

The parser pipeline uses a two-stage design that preserves byte-accurate offsets for link rewriting while producing clean text for FTS indexing. The core tension is that rewriting needs offsets into the *original* source, while indexing needs text with comments stripped and markers removed. Pre-processing the source before parsing would invalidate offsets; tracking comment state through the event stream is fragile. The solution is a pre-scan.

#### Stage 0: Comment region pre-scan

Before the main semantic pass, scan the raw source bytes for `%%` pairs (Obsidian comment delimiters) and record their byte ranges as comment regions in a sorted `Vec<Range<usize>>`. `%%` is only a delimiter in ordinary Markdown text: markers inside code spans, fenced or indented code blocks, math, and frontmatter are literal and must neither open nor close a comment. Otherwise a `LIKE '%%x'` in a code block pairs with a later real comment, hiding the prose in between from FTS and embeddings and indexing the private comment text instead. The scanner therefore first collects those literal ranges from a pulldown-cmark pass (skipped entirely when the source contains no `%%`) and pairs markers linearly outside them. A comment may still enclose a code block.

#### Stage 1: pulldown-cmark event stream

Parse the unmodified source with all options enabled and `into_offset_iter()` for byte ranges. Because the source is unmodified, all offsets are valid for rewriting.

#### Stage 2: Single-pass semantic processor

Walk the event stream once, maintaining a small state machine. For each event, the processor does three things simultaneously:

**a) Extract graph entities (using original byte offsets):**

- **Links:** For every `WikiLink` event, split `dest_url` on `#` to extract `(target_path, subpath)`. If the subpath starts with `^`, classify as block reference; otherwise heading reference. For `Tag::Image` with `WikiLink` link type, distinguish note embeds from image embeds by checking file extension. Classify `obsidian://` URIs as external links.
- **Block refs:** Obsidian accepts two forms. The common one is a trailing ` ^id` at the end of a paragraph, blockquote, or list-item line, which labels that paragraph, quote, or list item (including its more-indented children). The standalone form is a paragraph that is only `^[a-zA-Z0-9-]+`; it labels the preceding block and is the only way to label tables and code blocks. Inside a list, an ID on a continuation line labels the item that owns it, and lines in fenced or indented code within the list are literal. A caret that is not preceded by whitespace, is not at the end of the line, or sits inside code is not a block ID.
- **Headings:** Record level, text, byte offset.
- **Tags:** Match `#` followed by Unicode letters and digits plus `/`, `_`, and `-` in `Text` events, supporting nested hierarchies (`#tag/subtag`) and non-ASCII tags (`#tâche`). A `#` preceded by a tag character is not a tag, and a body made only of digits (and `/`) is rejected, matching Obsidian: `#1984` is not a tag but `#y1984` is.
- **HTML link detection:** Flag `<a href` and `<img src` patterns in `Html`/`InlineHtml` events for `doctor` diagnostic reporting.

**b) Build clean chunk text (with comments and markers stripped):**

- If the current event's byte range overlaps a comment region from Stage 0, suppress the text content. This prevents private `%%comment%%` content from leaking into chunks, FTS, and embeddings.
- Strip `==` highlight markers from text content (keep the highlighted text itself).
- Accumulate text into chunk buffers, splitting at heading boundaries per the chunking strategy.

**c) Extract frontmatter:**

- On `MetadataBlock` event, capture raw YAML text. Parse with `yaml_serde` (the YAML organization's maintained fork of the archived `serde_yaml`) for the canonical layer. Preserve the raw text for lossless roundtrip. `ParsedDocument::frontmatter` exposes its `Value` type; `properties::tests::frontmatter_yaml_semantics_are_pinned` pins the YAML behavior properties rely on, and `docs/investigations/yaml-parser-replacement.md` records why this crate and how equivalence was shown.

The public API is a single function returning a `ParsedDocument` struct that contains frontmatter, headings, block refs, links, tags, aliases, chunk texts, and diagnostics. The indexer never touches pulldown-cmark directly.

```
vulcan-core/src/parser/
    mod.rs              -- public parse_document() entry point
    options.rs          -- pulldown-cmark option configuration
    comment_scanner.rs  -- Stage 0: find %% comment regions
    semantic_pass.rs    -- Stage 2: event stream processor
    link_classifier.rs  -- dest_url splitting, subpath detection, obsidian:// handling
    tag_extractor.rs    -- inline tag regex matching
    block_ref.rs        -- block ID detection, preceding-block association
    types.rs            -- ParsedDocument, RawLink, RawHeading, RawBlockRef, RawTag, etc.
```

### Move-safe rewrite approach

- Persist both raw token text and resolved target identity.
- During a move or rename, query both inbound references to the moved identity and resolved outbound references originating in the moved document. Re-parse only affected source files and rewrite only the destination segment of each affected link; outbound relative links must be recalculated from the document's new location.
- Preserve original style choices such as wikilink vs Markdown-link syntax, embed marker, display text/alias, and heading or block suffix.
- Apply edits from the end of the file toward the start so offsets remain valid while patching.

For callouts specifically, treat them as blockquotes with Obsidian semantics rather than as a wholly separate document form. Obsidian defines a callout by placing `[!type]` on the first line of a blockquote, and callouts can contain ordinary Markdown and internal links.[14]

### Parser alternatives

`comrak` is the main alternative: it also supports source positions, front matter, GitHub-style alerts, and wikilinks.[15] However, `comrak` produces a full AST that must be materialized before patching, whereas `pulldown-cmark`'s event stream allows the rewrite engine to stream through a file, collect only the spans that need editing, and patch them in place without allocating a tree for the entire document. For rewrite-heavy operations across many files, this difference matters. `comrak` remains a reasonable choice if a richer AST is needed for other analysis passes, but it is secondary for the move-safe rewrite path.

Do not use `tree-sitter-markdown` as the canonical source of truth for vault correctness. Its own README states that it is not recommended where correctness is important and positions it primarily as a source of syntactical information for editors.[16]

## 9. Property handling strategy

Properties should be treated as soft-schema data with inconsistent types. A pure EAV model will become unpleasant to query, and a pure JSON blob will become unpleasant to index. Use a hybrid model.

### Recommended three-layer property model
1. Raw layer: preserve the exact frontmatter text or an equivalent lossless representation.
2. Canonical layer: parse into a normalized internal representation.
3. Query layer: project high-value fields into relational side tables.

### Writing frontmatter
Obsidian re-serializes the whole frontmatter on every `processFrontMatter` call and link rewrite, with eemeli's `yaml` (`stringify(data, null, { nullStr: "", lineWidth: 0 })`): block lists and maps, plain scalars where they read back as the same string and double quotes otherwise, literal blocks for multiline text, no comments, key order kept. Vulcan writes YAML the same way (`vulcan-core/src/frontmatter_yaml.rs`), so the two tools produce byte-identical frontmatter for the same data instead of churning each other's diffs. Whole-frontmatter writes (property round trips, templates, task and connector notes, mdbase records) use it for the whole block; surgical property edits use it for the one key they replace and leave the rest, comments included, as it was. Golden tests hold raw Obsidian before/after samples, and a generated fixture pins the port against `yaml` itself. Move rewrites still edit link text in place, so the layout around them is kept.

### Recommended distinctions
- missing vs null vs empty string vs empty list vs invalid
- scalar vs multivalue
- note properties vs file properties vs computed properties
- raw type vs normalized type

### Special-case first-class semantics for at least
- `aliases`
- `tags`
- link-valued properties
- file metadata (for example `file.name`, `file.ext`, `file.mtime`)

Obsidian documents several default properties, including `tags`, `cssclasses`, and `aliases`.[6] Bases and formulas are property-type aware, so the query layer must support typed comparisons and list operations.[3][4]

### Recommendation
- Store canonical property payloads in JSON or JSONB.
- Materialize relational projections for scalar properties, multivalue properties, and link-valued properties.
- Keep a property catalog that records observed names, namespaces, dominant types, and usage counts.

This preserves vault fidelity while still enabling performant filtering and sorting.

## 10. Full-text search architecture

Use SQLite FTS5 as the exact-search backbone. Prefer an external-content table so the FTS index can reference content stored in ordinary cache tables rather than duplicating it. SQLite documents external-content tables explicitly, but also notes that they require the application to keep the index synchronized with the content table.[7]

Recommended indexed units:

- note title / filename
- aliases
- headings
- body chunks
- selected property text

The FTS query surface should remain simple and predictable. Do not attempt to encode every Obsidian search operator in version 1. Focus on reliable term lookup, phrase search, snippets, and ranking that can be composed with relational filters.

### Post-v1 search evolution (Roadmap 9.6)

After the core FTS infrastructure is stable, the search engine evolves toward Obsidian-compatible operators and richer query syntax. The key design constraints for this evolution:

- **Single query engine, multiple surfaces.** All search parsing and execution lives in `vulcan-core/src/search.rs`. The CLI (`vulcan search`), browse TUI (Ctrl-F), the current single-vault HTTP API (`/search`), and the later daemon/web layers all call `search_vault()` with a `SearchQuery` — improvements land everywhere at once. Daemon/web search should therefore be treated as reuse of an earlier foundation contract, not as a later-phase redesign.
- **Inline operators extend the existing token stream.** New operators (`file:`, `content:`, `section:`, `line:`, `block:`, `match-case:`, `task:`, `task-todo:`, `task-done:`) are extracted during query preparation alongside the existing `tag:`, `path:`, and `has:` filters. Most translate to SQL filters or FTS5 column specifiers; scope operators (`section:`, `line:`, `block:`) require post-FTS filtering against chunk structure.
- **Post-FTS filter pipeline.** Operators that cannot be expressed in FTS5 (case-sensitive match, line/block/section co-occurrence, task filtering, regex) run as a post-filter stage after FTS hits are collected but before ranking and truncation. This keeps the FTS index simple while supporting rich query semantics.
- **Bracket property syntax `[prop:val]` shares the filter engine.** Inline property expressions are lowered to the same `FilterExpression` structs used by `--where`, ensuring identical semantics.
- **Inline regex (`/pattern/`)** bypasses FTS and runs as a content scan, optionally narrowed by co-occurring keyword terms for performance.
- **Parenthesized boolean grouping** extends the lexer and `compose_fts_query()` to emit FTS5-native parentheses.

See `docs/ROADMAP.md` §9.6 for the full operator table, implementation plan, and cross-cutting integration notes (HTTP API, indexer, explain diagnostics).

## 11. Native vector search and clustering

Vector search should be implemented as a second derived index. Do not embed vectors directly into the graph tables.

### Recommended approach
- Embed chunks, not whole notes.
- Store vectors keyed by `chunk_id` and embedding model id.
- Keep model metadata: provider, model name, dimensions, normalization, chunking version.
- Re-embed only changed chunks.
- Use hybrid retrieval: FTS candidate generation, vector similarity, optional reranking.

`sqlite-vec` is a strong embedded-first fit for this project because it stores and queries float, int8, and binary vectors in `vec0` virtual tables and supports metadata columns. However, it is explicitly pre-v1, so it should be wrapped behind a small abstraction layer rather than imported deep into the architecture.[8]

Clustering should run in application code, not inside SQLite. Persist results back into the cache only as derived artifacts such as cluster ids, labels, centroids, or neighbor tables.

### Embedding provider architecture

The embedding pipeline must be pluggable. The primary target is any OpenAI-compatible embedding endpoint, which covers OpenRouter, Ollama, and custom backend proxies. Additional providers can be added later behind the same trait boundary.

Recommended design:

- Define an `EmbeddingProvider` trait with a minimal surface: accept a batch of text chunks, return a batch of vectors (or per-chunk errors). The trait should also expose model metadata (dimensions, normalization, max batch size, max input tokens).
- Ship a default `OpenAICompatibleProvider` that speaks the `/v1/embeddings` HTTP contract. Configuration requires a base URL, an optional API key, and a model name. This single implementation covers OpenAI, OpenRouter, Ollama (`http://localhost:11434/v1/embeddings`), and any proxy that implements the same contract.
- Batch requests according to the provider's advertised limits. Use the blocking HTTP client with bounded concurrency (scoped worker threads, at most `max_concurrency` requests in flight) to avoid overwhelming local or rate-limited remote endpoints; `vulcan-core` and `vulcan-embed` stay synchronous, and only the daemon wraps them at an async boundary.
- Handle transient failures with exponential backoff and per-chunk error recording. A failed chunk should not block the rest of the batch; record the failure in the diagnostics table and retry on the next indexing pass.
- Store the provider name, model name, and dimensions alongside each vector row so that vectors from different models are never mixed in similarity queries.
- Support a `--provider` or config-file field to select the active provider. Default to a no-op or explicit error if no provider is configured, rather than silently skipping embedding.
- Keep the provider abstraction in its own module so that adding a future native/ONNX-based local provider does not require touching the indexing pipeline.

## 12. Bases support

Treat Bases support as read-mostly and subset-first.

Facts to incorporate:

- Bases are saved as `.base` files.
- The syntax is YAML-based.
- Bases define views, filters, and formulas.[3][4]

Implementation guidance:

- Parse `.base` files into a validated internal model.
- Start with table-oriented querying and file/property formulas that map cleanly to the cache.
- Surface unsupported features as diagnostics rather than silent misbehavior.
- Separate parsing from evaluation so the parser can remain stable while the evaluator matures.

Do not hard-wire the evaluator directly to frontmatter blobs. Bases needs access to both note properties and computed file fields.

A view's `type` selects a renderer, not a query: plugins add their own (Bases Chart Views, TaskNotes calendars, calendar-bases). Vulcan evaluates every view whatever its type, keeps the keys it does not interpret as the view's `plugin_config`, and edits `.base` files in place so plugin keys survive. A plugin family whose semantics matter gets a hand-written adapter in `vulcan-core`. The chart plugins (Bases Chart Views, Charts for Bases, Agate's Vega-Lite subset) each read their keys into one chart description (`bases_chart_plugins.rs`), `bases_charts.rs` computes its aggregated series over the view's rows, and `bases_chart_render.rs` draws it as static SVG or text; every other type, and any chart an adapter cannot read, falls back to a table. Vulcan does not read plugin JavaScript. Contract: [`docs/specs/bases-plugin-views.md`](specs/bases-plugin-views.md).

### Query model beyond version 1

Do not make `.base` syntax the canonical query language for the whole product. Bases should remain the saved view and report layer, while the core query engine should be defined independently.

Recommended direction:

- Define a canonical internal query model or AST that captures source, filters, projections, sort, grouping, pagination, and mutation targets.
- Compile multiple frontends into that same internal model: convenience CLI flags, a compact human query DSL, stable JSON payloads for agents and automation, and `.base` files.
- Keep Bases optimized for persisted, shareable views rather than as the only ad hoc query surface.
- Build future query-driven mutation commands on top of the same model so querying and editing use one semantic layer rather than parallel implementations.

This keeps the cache schema private, avoids exposing raw SQL as a long-term product contract, and lets both humans and agents work against one stable query abstraction.

**Current state (2026-10).** The direction above is the intent, not what every frontend does today. The frontends share foundations rather than one canonical AST: the Bases/Dataview expression parser and evaluator (`crate::expression`), the `file.*` resolver, and the shared note planner (`plan::NotePlan` over `predicate::Predicate` atoms, with tag and folder sources selected in SQL; see [`docs/specs/query-architecture.md`](specs/query-architecture.md) §4.3–4.7). Each frontend keeps its own syntax, plan, and dialect-specific steps:

- **Native queries** (`query` DSL and JSON, CLI filter flags, `ls`, saved reports, MCP and serve handlers) parse into `QueryAst`. Typed predicates lower directly to structured note filters, which become a SQL source or an expression; expression filters go to the expression engine; both run through the note planner. Query-driven mutations (`update`, `unset`) take note filter strings rather than a `QueryAst` and select their notes through the same note-filter path.
- **Bases** parse `.base` files into their own validated model. Base and view filters are Vulcan expressions executed as note filters through the same planner; formulas, grouping, summaries, and views stay Bases-specific. A `.base` file does not compile into `QueryAst`.
- **DQL** compiles to its own `CompiledDqlQuery` pipeline (`dql::compile`, `dql::eval`; see §12b). Its expressions use the shared parser and evaluator, and its `FROM` source plus a leading `WHERE` decided on stored fields select candidates through the note planner.
- **mdbase** queries compile to `StructuredQueryPlan`, a richer plan whose filters and projections are CEL expressions executed by mdbase's CEL engine over its record cache.
- **Tasks plugin queries** (`tasks query`) have their own DSL parser and evaluator, sharing only value comparison with the expression engine. Date filters resolve their dates to inclusive day ranges as the plugin documents them (`vulcan-core/src/tasks/dates.rs`): absolute dates and numbered ranges, `today`-relative dates, and last/this/next periods, counted from the device's local day. The plugin reads other free text with the chrono library; Vulcan rejects such dates with an error instead of guessing a different day.
- **JavaScript** (DataviewJS and Templater) is a separate compatibility surface with no query model of its own: `dv.pages()` resolves sources as DQL `FROM` does, and `dv.query()` runs DQL.

Unifying these into one executor is not planned work; Roadmap 9.29.10 sets the threshold for extracting further shared operations.

### Interactive Bases workflows

Post-v1 interactive Bases support should be layered on top of the same query and mutation engine rather than inventing a separate TUI-only model.

Recommended direction:

- Keep diagnostics available, but hide the diagnostics panel by default and make it toggleable for debugging or view-authoring work.
- Expand the detail pane into a richer inspector that shows both structured row data and a file preview.
- Support a full-screen preview mode for the selected note so users can inspect more content without leaving the TUI.
- Add editing in stages: start with note/property edits and other safe structured mutations, then consider broader note editing.
- If full in-TUI text editing remains too limited for some workflows, allow an optional handoff to an external editor while preserving the same validation and rescan path on return.
- Treat future Bases-view editing as a higher-level workflow that edits validated view models and writes them back through a serializer, rather than patching `.base` files with ad hoc string edits.
- **Note creation from Bases views** should match Obsidian's behavior: when creating a new note from within a Bases view (TUI `n` hotkey or CLI `bases create`), derive the target folder and initial properties from the view's filter context. For example, a view filtering on `file.inFolder("Projects")` and `status = "todo"` should create new notes in `Projects/` with `status: todo` pre-populated in frontmatter. This avoids the user having to manually specify the folder or duplicate the view's constraints. Filter analysis should walk the filter tree to extract folder and equality constraints; range/contains filters should not be derived. A configurable `create_template` key per `.base` file allows associating a template with a view.

The preferred sequence is to make note and property editing solid before attempting create/delete/rename/edit flows for Bases views themselves.

## 12b. Dataview-compatible metadata and querying

Many Obsidian vaults rely heavily on the Dataview community plugin for inline metadata and dynamic queries. Vulcan should support Dataview-style conventions as a first-class concern rather than treating them as opaque plugin syntax. The goal is a documented Dataview compatibility surface: DQL queries, inline fields, and implicit metadata that Dataview users rely on should produce equivalent results, and any construct Vulcan evaluates differently or not at all must surface as a diagnostic rather than silently different output. Consistent with the capability model in §4, exact upstream parity is a compatibility-profile promise, not a constraint on the native query model.

**Reference material:** `references/obsidian-dataview/docs/` (full Dataview documentation), `references/datacore/` (Datacore successor plugin for forward-looking type model).

### Inline fields

Dataview extends Obsidian's property model beyond YAML frontmatter with inline fields written directly in note body text:

- **Key-value fields:** `key:: value` — a key followed by `::` and a value, written on its own line or inline within a paragraph. The value extends to the end of the line.
- **Parenthesized fields:** `(key:: value)` — same semantics but rendered without the key in Obsidian's reading mode.
- **Bracket fields:** `[key:: value]` — same semantics, rendered as just the value as a clickable link-like element.

Inline fields should be extracted during the parsing pipeline (Stage 2 of the parser) and stored alongside frontmatter properties. The property model already distinguishes `origin_context` for links; properties should carry a similar provenance indicator (`frontmatter`, `inline`, `inline_paren`, `inline_bracket`) so that roundtrip editing and diagnostics can distinguish them.

### Recommended inline field handling

- Extract inline fields during the semantic pass by detecting `key:: value` patterns in `Text` events, excluding content inside code blocks, math blocks, and comment regions.
- Keep inline field keys as written, as Dataview does: trimmed, with Markdown formatting tokens stripped (`**Due Date**` → `Due Date`, `_italic_` → `italic`), but case and inner spacing preserved, like frontmatter keys. Lookups by name in DQL, Bases, and filters fall back to a case- and punctuation-insensitive match, and DataviewJS pages also expose Dataview's canonical names (`due-date`). Emoji keys require bracket syntax: `[🎅:: value]`.
- Store inline fields in the existing `property_values` table with an `origin` column indicating extraction source. A single note may define the same property in both frontmatter and inline fields, and both rows are stored. Two surfaces then see them differently, by design: the merged page object used by DQL, DataviewJS, and inline expressions follows Dataview and collects every occurrence of a key into a list (see *Duplicate keys become lists* below); the typed relational projection used by `--where` filters, sorting, and Bases keeps the frontmatter value authoritative for that key's type, while inline occurrences remain queryable by origin.
- Inline fields that contain link syntax (`[[Target]]`) should be detected and stored as link-valued properties, consistent with existing link-valued frontmatter handling.
- As in Dataview, fields on plain (non-task) list items, nested ones included, are page fields too, collected ahead of paragraph fields; fields on task items belong only to their tasks.
- The property catalog should track inline field usage alongside frontmatter usage.

### Automatic type inference on inline field values

Inline field values must be automatically parsed into typed values during extraction, matching Dataview's type inference rules. Without this, comparisons like `WHERE due <= date(today)` fail because `due` would be stored as text.

**Inference rules** (applied in order, first match wins):
1. **Link:** Value matches `[[...]]` syntax → Link type
2. **Boolean:** Value is exactly `true` or `false` (case-sensitive) → Boolean type
3. **Date:** Value matches ISO 8601 patterns (`2026-04-01`, `2026-04-01T14:30`, `2026-04`, year-month) → Date type
4. **Duration:** Value matches duration patterns (`3 hours`, `1d 3h 20m`, `2 years`) → Duration type
5. **Number:** Value is a valid numeric literal (`42`, `3.14`, `-7`) → Number type
6. **List:** Value is two or more of Dataview's inline atoms separated by commas, covering the whole value → List type, each item typed as its atom. The atoms are dates, durations, double-quoted strings, `#tags`, `[[links]]`, booleans, numbers, and `null`; `[[A]], [[B]]`, `1, 2.5`, and `"a", "b"` are lists. **Important:** plain words are not atoms, so `a, b, c` stays a single Text value, and a duration takes its own commas (`1 day, 2 hours` is one Duration).
7. **Text:** Everything else → Text type (default)

**YAML frontmatter arrays vs inline arrays:** YAML `key: [a, b, c]` and bullet-list forms produce List type. Inline field `key:: "a", "b", "c"` (quoted) or `key:: [[A]], [[B]]` produces List type, but `key:: a, b, c` (unquoted words) produces Text. This asymmetry matches Dataview behavior.

**Duplicate keys become lists:** If the same key appears multiple times (in frontmatter or inline fields), values are collected into a List.

### Implicit file metadata (`file.*` namespace)

Dataview exposes a comprehensive set of implicit metadata fields on every note, accessible via the `file` namespace. Vulcan must synthesize these from existing cache tables at query time rather than storing them redundantly.

| Field | Type | Source |
|-------|------|--------|
| `file.name` | Text | `documents.filename` (without extension) |
| `file.path` | Text | `documents.path` (full vault-relative path) |
| `file.folder` | Text | Parent directory of `documents.path` |
| `file.ext` | Text | File extension (typically `md`) |
| `file.link` | Link | Synthetic link to the file |
| `file.size` | Number | `documents.file_size` (bytes) |
| `file.ctime` | Date+Time | File creation (birth) time read from the local filesystem at query time, falling back to `mtime` where unavailable. Device-local: a clone or sync resets it, so portable workflows should use a `created` property |
| `file.cday` | Date | `file.ctime` with time stripped |
| `file.mtime` | Date+Time | `documents.modified_at` |
| `file.mday` | Date | `file.mtime` with time stripped |
| `file.tags` | List | All tags, broken down by level (`#A/B` → `[#A, #A/B]`) — from `tags` table |
| `file.etags` | List | Explicit tags only (not broken down) — from `tags` table |
| `file.inlinks` | List\<Link\> | Files linking to this file — from `links` table (reverse) |
| `file.outlinks` | List\<Link\> | Links from this file — from `links` table |
| `file.aliases` | List | Aliases from frontmatter — from `property_values` where `key = 'aliases'` |
| `file.tasks` | List\<Task\> | All task items in file — from `tasks` table |
| `file.lists` | List\<ListItem\> | All list items including tasks — from `list_items` table |
| `file.frontmatter` | Object | Raw frontmatter key-value pairs |
| `file.day` | Date\|null | Date extracted from filename (`yyyy-mm-dd` or `yyyymmdd` patterns), or null |
| `file.starred` | Boolean | Whether the file is bookmarked (requires `.obsidian/` bookmarks data) |
| `file.bindings` | List | Vulcan extension: the note's typed edges to remote objects from the stored binding projection (`docs/specs/binding-graph.md`); not part of Dataview's page object |
| `file.relationships` | List | Vulcan extension: the note's typed relationships from the `[relationships]` registry (`type`, `origin`, `target`, `link`), derived from its links when read (`docs/guide/relationships.md`); not part of Dataview's page object |

**Implementation:** The `file.*` namespace should be resolved lazily at query evaluation time by a `FileMetadataResolver` that reads from existing cache tables. No separate storage is needed. The resolver must handle missing data gracefully (e.g., `file.starred` returns `false` if bookmarks data is unavailable).

**`file.day` resolution:** The first match wins: the note's date under the configured periodic-note conventions (§12b, Roadmap 9.16), then a filename matching `yyyy-mm-dd` or `yyyymmdd`, then a frontmatter `date` field (case-insensitive) with a valid date value. Returns `null` otherwise. Without periodic-note configuration this reduces to Dataview's filename-then-`date` rule.

**`file.tags` subtag expansion:** `file.tags` breaks hierarchical tags into all ancestor levels: `#A/B/C` → `[#A, #A/B, #A/B/C]`. `file.etags` returns only the explicit tags as written. In FROM sources, `FROM #A` matches notes with `#A`, `#A/B`, `#A/B/C`, etc. (subtag inheritance).

### List item extraction and metadata

Dataview treats all list items (not just tasks) as structured data accessible via `file.lists`. This is required for FLATTEN-based queries that iterate over list content.

List items should be extracted during the semantic pass and stored in a `list_items` table:

| Field | Type | Description |
|-------|------|-------------|
| `id` | Text | Primary key |
| `document_id` | Text | Foreign key to `documents` |
| `text` | Text | Full text content including inline field annotations |
| `line_number` | Integer | 1-based line number in source file |
| `line_count` | Integer | Number of source lines this item spans |
| `byte_offset` | Integer | Byte offset in source file |
| `section_heading` | Text\|null | Nearest ancestor heading text |
| `section_link` | Text\|null | Link to containing section |
| `parent_item_id` | Text\|null | Foreign key to parent list item (for nesting) |
| `is_task` | Boolean | Whether this item is a task (`- [ ]` syntax) |
| `block_id` | Text\|null | Block ID if defined via `^blockId` syntax |

Tasks are a subset of list items. The existing `tasks` table should reference `list_items` (or be merged with it) so that `file.lists` returns all items and `file.tasks` returns only those where `is_task = true`.

**List item query fields** (synthesized at query time, matching Dataview):

| Field | Type | Description |
|-------|------|-------------|
| `text` | Text | Full text including annotations |
| `line` | Number | Line number in file |
| `lineCount` | Number | Lines spanned |
| `path` | Text | Containing file path |
| `section` | Link | Link to containing section |
| `link` | Link | Link to closest linkable block |
| `tags` | List | Tags within this item's text |
| `outlinks` | List | Links within this item's text |
| `children` | List | Child list items |
| `parent` | Number\|null | Parent item line number |
| `task` | Boolean | Whether this is a task |
| `annotated` | Boolean | Whether text contains inline fields |
| `blockId` | Text\|null | Block ID if present |

### Task metadata

Tasks extend list items with additional fields, synthesized at query time:

| Field | Type | Description |
|-------|------|-------------|
| `status` | Text | Character inside brackets (e.g., `" "`, `"x"`, `"/"`) |
| `checked` | Boolean | `true` if status is non-empty (any character other than space) |
| `completed` | Boolean | `true` if status is `"x"` (case-insensitive) |
| `fullyCompleted` | Boolean | `true` if this task and all subtasks are completed (recursive check) |
| `visual` | Text | Rendered display text (may differ from `text` when overridden in DataviewJS) |

**Tasks plugin emoji shorthand:** Many vaults use the Tasks plugin's emoji syntax for date fields. These should be detected during task text parsing and stored as task-scoped properties:

| Field | Emoji | Example |
|-------|-------|---------|
| `due` | `📅` (`📆`, `🗓️` also read) | `📅 2026-04-01` |
| `completion` | `✅` | `✅2026-03-15` |
| `created` | `➕` | `➕2026-01-01` |
| `start` | `🛫` | `🛫2026-02-01` |
| `scheduled` | `⏳` | `⏳2026-03-01` |
| `cancelled` | `❌` | `❌ 2026-03-20` |
| `on-completion` | `🏁` | `🏁 delete` |

Priorities use `🔺` highest, `⏫` high, `🔼` medium, `🔽` low, and `⏬` lowest; `⌛` is accepted for `scheduled`. These symbols follow the Tasks plugin's `DefaultTaskSerializer`, and Vulcan writes the canonical first symbol of each field.

Task completion state mapping: `x` = done, ` ` = todo, `/` = in-progress, `-` = cancelled. Support custom status characters via `.vulcan/config.toml`.

### Nested task query semantics

As in Dataview, each task matches the WHERE clause on its own, and a matching task's subtasks stay in its `children` whether or not they match. Results render as Dataview's task view shows them: one list in which a task whose parent is also listed shows only beneath it, with no per-file headings, and with GROUP BY each key as a fourth-level heading (deeper for nested groups) over its tasks. The result count counts tasks, including those inside groups.

- `fullyCompleted` checks the entire subtree recursively — a task is only `fullyCompleted` if it and every descendant task are completed.
- `children` on a task/list item returns direct children only (not flattened).
- Tasks inherit page-level fields (frontmatter, inline fields) from their containing note.

### Data type system

Dataview has a richer type system than YAML frontmatter alone. The expression evaluator must handle all eight types:

| Type | Literal syntax | Notes |
|------|---------------|-------|
| **Text** | `"hello"` | Default; catch-all for unrecognized values |
| **Number** | `6`, `3.14`, `-80` | Standard numeric |
| **Boolean** | `true`, `false` | Case-sensitive |
| **Date** | `date(2026-04-01)`, `date(today)` | ISO 8601; optional time and timezone |
| **Duration** | `dur(3 hours)`, `dur(1d 3h 20m)` | Compound units supported |
| **Link** | `[[Page]]`, `[[Page\|Display]]` | First-class type, not just text |
| **List** | `[1, 2, 3]` | Array; duplicate keys in frontmatter become lists |
| **Object** | `{ a: 1, b: 2 }` | Key-value map from YAML |

**Date properties** are accessible via dotted access: `date.year`, `date.month`, `date.day`, `date.hour`, `date.minute`, `date.second`, `date.weekday`, `date.week`, `date.weekyear`, `date.millisecond`.

**Date literals** include shortcuts: `date(today)`, `date(now)`, `date(tomorrow)`, `date(yesterday)`, `date(sow)` / `date(eow)` (start/end of week), `date(som)` / `date(eom)` (start/end of month), `date(soy)` / `date(eoy)` (start/end of year).

**Duration units:** `s`/`sec`/`second`, `m`/`min`/`minute`, `h`/`hr`/`hour`, `d`/`day`, `w`/`wk`/`week`, `mo`/`month`, `yr`/`year`.

**Type coercion and arithmetic rules:**
- `Date - Date` → Duration
- `Date + Duration` → Date
- `Date - Duration` → Date
- `Duration + Duration` → Duration
- `String + Number` → String (concatenation)
- `String * Number` → String (repeat)
- Type checking via `typeof(field)` returns `"number"`, `"string"`, `"date"`, `"duration"`, `"array"`, `"object"`, `"link"`, `"boolean"`, `"function"`.

**Null handling and comparison ordering:**
- `null` is ordered before all non-null values in comparisons. `null < 0` is true, `null <= date(today)` is true.
- `null` propagates through most arithmetic and function calls (result is `null`).
- Use `nonnull(array)` to filter nulls from lists, `default(field, fallback)` for null coalescing.
- In SORT, `null` values appear first in ascending order, last in descending.
- In GROUP BY, rows with `null` group key form a separate group with `key = null`.
- **Best practice in queries:** guard with `typeof(field) = "date"` or `field != null` before comparisons to avoid surprising null-ordering behavior.

**Date timezone semantics:** `date(today)`, `date(now)`, `date(sow)`, etc. use the local timezone. `localtime(date)` converts a UTC date to local time. Vulcan defaults to the system timezone; `[dataview] timezone` overrides it with an IANA name (`Europe/Berlin`), `UTC`, or a fixed offset (`+05:30`). DQL keeps dates as wall-clock times and reads a written offset as a shift to UTC, so unlike Dataview it does not remember a date's zone.

### DQL expression language

The DQL expression language is substantially richer than Bases filter expressions. The expression evaluator must support:

**Operators:**
- Arithmetic: `+`, `-`, `*`, `/`, `%` (work on numbers; `+` concatenates strings; `-` on dates yields duration)
- Comparison: `=`, `!=`, `<`, `>`, `<=`, `>=` (work across types with Dataview's ordering rules)
- Boolean: `AND`, `OR`, `!` (prefix negation)

**Field access:**
- Direct: `fieldname` (case-insensitive, spaces normalized to hyphens)
- Dotted: `object.field` or `object["field"]`
- Array indexing: `array[0]`, `array[expr]` (0-indexed)
- Link indexing: `[[Note]].field` — accesses a field on the linked page (cross-note join)
- Keyword escape: `row["where"]` — for fields that collide with reserved words

**Lambda expressions:**
- Syntax: `(arg1, arg2) => expression`
- Used in: `filter()`, `map()`, `reduce()`, `all()`, `any()`, `none()`, `minby()`, `maxby()`

**Column aliases:** `field AS "Display Name"` in TABLE/LIST projections.

**WITHOUT ID:** `TABLE WITHOUT ID` / `LIST WITHOUT ID` suppresses the automatic first column (file link). As in Dataview, a `TABLE` needs no columns (it lists only the file), `//` starts a comment that runs to the end of the line, `&` and `|` spell `and` and `or`, which give booleans, and expressions take object literals (`{a: 1}`), identifiers with letters and emoji from any script, tags with any characters but punctuation, and dates with a named zone (`2021-08-15T12:40:50[Europe/Paris]`).

### Built-in function library

Vulcan must implement the full Dataview function library. Functions automatically **vectorize** over arrays: `lower(["YES", "NO"])` returns `["yes", "no"]`.

**Type constructors:** `date(any)`, `date(text, format)`, `dur(any)`, `number(string)`, `string(any)`, `link(path, [display])`, `embed(link, [embed])`, `elink(url, [display])`, `typeof(any)`, `object(key, value, ...)`, `list(value1, value2, ...)`

**Numeric:** `round(n, [digits])`, `trunc(n)`, `floor(n)`, `ceil(n)`, `min(a, b, ...)`, `max(a, b, ...)`, `sum(array)`, `product(array)`, `average(array)`, `reduce(array, operand)`, `minby(array, func)`, `maxby(array, func)`

**Array/list:** `length(array|object)`, `sort(list)`, `reverse(list)`, `unique(array)`, `flat(array, [depth])`, `slice(array, [start, [end]])`, `nonnull(array)`, `firstvalue(array)`

**Predicate/iteration:** `contains(obj|list|string, value)`, `icontains(...)`, `econtains(...)`, `containsword(string, value)`, `all(array, [predicate])`, `any(array, [predicate])`, `none(array, [predicate])`, `filter(array, predicate)`, `map(array, func)`, `join(array, [delimiter])`

**String:** `lower(s)`, `upper(s)`, `startswith(s, prefix)`, `endswith(s, suffix)`, `substring(s, start, [end])`, `split(s, delimiter, [limit])`, `replace(s, pattern, replacement)`, `regextest(pattern, s)`, `regexmatch(pattern, s)`, `regexreplace(s, pattern, replacement)`, `truncate(s, length, [suffix])`, `padleft(s, length, [padding])`, `padright(s, length, [padding])`

**Object:** `extract(object, key1, key2, ...)`

**Date/duration:** `dateformat(date, string)`, `durationformat(duration, string)`, `striptime(date)`, `localtime(date)`. Format strings use Luxon's `toFormat` tokens in English (`yyyy`, `MMMM`, `dd`, `EEEE`, `h`, `a`, `HH`, `mm`, `ss`, `o`, `W`, `kkkk`, `T`, `DDD`, and so on), with text in single quotes taken literally; `YYYY` and `DD` keep their year and day meanings for older Vulcan formats.

**Utility:** `default(field, value)` (null coalescing, vectorizes), `ldefault(list, value)` (non-vectorizing), `choice(bool, left, right)` (ternary), `display(any)` (empty for null), `hash(seed, [text], [variant])` (Dataview's cyrb53, so values match Dataview's), `currencyformat(number, [currency])`, `meta(link)` (returns link metadata: `.path`, `.display`, `.embed`, `.type`, `.subpath`)

Lambdas can be called in place, as in Dataview: `((a, b) => a + b)(1, 2)`. Dataview's own expression tests (`src/test/function/`) run against this evaluator as `vulcan-core/src/expression/dataview_reference/`, regenerated with `scripts/generate_dataview_reference_cases.py`; the one listed divergence is that a date difference is milliseconds, without the calendar units Luxon gives it. Its parser tests (`src/test/parse/`) are ported by hand alongside, against the DQL parser, inline field extraction, and task indexing; their listed divergences are that DQL dates are instants shown in the configured zone, so a written offset or zone does not stay with the date, and that there is no `csv()` source.

### Dataview Query Language (DQL)

Dataview defines a SQL-like query language written in fenced code blocks (` ```dataview `). The core query types are:

- **TABLE** — tabular output with configurable columns (expressions evaluated per row)
- **LIST** — flat or grouped list of matching notes, with optional per-note expressions
- **TASK** — query and display tasks (`- [ ]` items) from matching notes, with task-specific filters
- **CALENDAR** — date-based calendar view of matching notes

A DQL query follows this general structure:

```
TABLE|LIST|TASK|CALENDAR [expressions]
FROM <source>
WHERE <filter>
SORT <field> ASC|DESC
GROUP BY <field>
FLATTEN <field>
LIMIT <n>
```

**FROM sources** select the initial note set:
- `#tag` — notes with a given tag (includes subtags)
- `"folder"` — notes in a folder (includes subfolders)
- `"folder/File"` or `"folder/File.md"` — single specific file
- `[[note]]` — notes linking **to** this file (incoming links / backlinks)
- `outgoing([[note]])` — notes linked **from** this file (outgoing links)
- `[[]]` or `[[#]]` — files linking to the current file (self-reference)
- Boolean combinations: `#tag AND "folder"`, `#a OR #b`, `-#excluded` or `!#excluded`
- Parenthesized grouping: `(#tag1 OR #tag2) AND "folder"`

**Data commands** are executed in the order they appear (except FROM, which must come first if present):

- **WHERE** (0+): Filter rows where expression evaluates to truthy. Supports comparisons, boolean logic, function calls, type checking, and existence checks (`field` alone is truthy if present and non-null).
- **SORT** (0+): `SORT field [ASC|DESC], field2 [ASC|DESC]`. Multi-key with tiebreakers. Default: ascending.
- **GROUP BY** (0+): `GROUP BY field` or `GROUP BY (expr) AS name`. Produces `{ key, rows }` objects. After grouping, `rows.field` extracts a list of that field from all rows in the group.
- **FLATTEN** (0+): `FLATTEN array_field` or `FLATTEN (expr) AS name`. Expands each array element into its own result row, inheriting other fields from the source row.
- **LIMIT** (0+): `LIMIT n`. Cap result count.

### Recommended DQL implementation

DQL shares Vulcan's expression parser and evaluator, `file.*` resolver, note planner, and cache tables with Bases and native queries, so there is one set of semantics for fields, functions, and comparisons. It does not compile into `QueryAst`: DQL's sequential data commands (repeated `WHERE`, `FLATTEN`, `GROUP BY` producing `rows`, TASK/CALENDAR modes, and `this`) do not fit the single-pass note query model, so DQL compiles to its own `CompiledDqlQuery` plan evaluated by `dql::eval`. Candidate rows come from the shared note planner (`plan::NotePlan`): the `FROM` source, and a leading `WHERE` whose predicate atoms decide rows on stored fields; every later command runs through the shared expression evaluator. There is no plan to make `QueryAst` express the DQL pipeline (see §12, current state).

Links in `TABLE` columns and `LIST` values point at the notes they resolve to from the page each row comes from, as Dataview stores links when it indexes a page: `who:: [[../../People/Sven]]` and `also:: [[Sven]]` both yield `[[People/Sven]]`, keeping subpath, display text, and embedding; a link that resolves to no note stays as written. Field access through a link (`who.role`) resolves the same way, `./` and `../` targets included. Rendered as Markdown, a link without display text gets Dataview's title (`[[People/Sven|Sven]]`, `[[Note#Plan|Note > Plan]]`); Dataview also writes the target's `.md` extension, which Obsidian shows identically.

- **Parser:** Hand-rolled recursive descent parser for DQL syntax, producing the internal query AST. DQL is simple enough that a full parser generator is unnecessary.
- **FROM → source resolution:** Translate FROM clauses to the existing source/filter primitives. Tag and folder sources map to SQL filters on the `tags` and `documents` tables. Link sources map to joins on the `links` table. `outgoing([[note]])` uses a forward join on `links`.
- **WHERE → filter expressions:** DQL WHERE expressions use the Bases expression language's parser and evaluator (Phase 4.5); a leading `WHERE` lowers to the shared predicate atoms the note planner decides on stored fields. The expression evaluator must be extended with the full DQL function library, lambda support, link indexing, and date/duration arithmetic.
- **TABLE columns / LIST expressions → projections:** DQL column expressions compile to the same projection model used by Bases formulas. Support `AS "alias"` for column headers and `WITHOUT ID` to suppress the file link column.
- **TASK queries:** Operate on the `list_items`/`tasks` tables rather than the `documents` table. Task-level fields (`status`, `checked`, `completed`, `fullyCompleted`) are synthesized by the query evaluator. Results are grouped by source note.
- **CALENDAR queries:** Require a date-valued field per note. The CLI rendering shows a date-grouped list; calendar grid rendering is a WebUI concern.
- **GROUP BY:** Produces `{ key, rows }` result objects. The evaluator must support `rows.field` access (extracts a list of that field from all grouped rows) and aggregation functions over `rows`. Because a group's rows come from different notes, a relative link (`[[../People/Sven]]`) in a row or the key resolves when grouping, against the note it was written in. As in Dataview, links compare, sort, and group by target (path, then heading or block), not by display text, so `[[A|x]] = [[A]]`.
- **FLATTEN:** Denormalizes arrays into individual rows. Each element becomes a separate result row inheriting all non-flattened fields from its parent. Multiple FLATTEN clauses compose sequentially.
- **LIMIT:** Applied after all other data commands.

### Dataview plugin settings compatibility

Vaults may have customized Dataview behavior via `.obsidian/plugins/dataview/data.json`. Vulcan should read and respect these settings for seamless migration:

| Setting | Default | Effect |
|---------|---------|--------|
| `inlineQueryPrefix` | `"="` | Prefix for inline DQL expressions (e.g., `` `= expr` ``) |
| `inlineJsQueryPrefix` | `"$="` | Prefix for inline DataviewJS expressions (e.g., `` `$= dv.current()` ``) |
| `enableDataviewJs` | `true` | Whether DataviewJS blocks are evaluated |
| `enableInlineDataviewJs` | `false` | Whether inline DataviewJS expressions are evaluated |
| `taskCompletionTracking` | `false` | Auto-annotate completion date on task check |
| `taskCompletionUseEmojiShorthand` | `false` | Use emoji format for completion annotation |
| `taskCompletionText` | `"completion"` | Field name for completion date annotation |
| `recursiveSubTaskCompletion` | `false` | Checking parent also checks all children |
| `displayResultCount` | `true` | Show result count in query output headers |
| `defaultDateFormat` | `"MMMM dd, yyyy"` | Default format for `dateformat()` |
| `defaultDateTimeFormat` | `"h:mm a - MMMM dd, yyyy"` | Default format for datetime display |
| `maxRecursiveRenderDepth` | `4` | Max depth for inline expression nesting |
| `primaryColumnName` | `"File"` | Header text for the auto-generated file column in TABLE |
| `groupColumnName` | `"Group"` | Imported but unused, as in Dataview: the group key column takes the `GROUP BY` field's alias or text, and DQL JSON results name it in `group_column` |

This file is one of the frozen legacy runtime defaults (§14): it is read at config load beneath `.vulcan/config.toml` and `.vulcan/config.local.toml`, fills only values the Vulcan config leaves unset, and falls back to Vulcan defaults for missing keys. `vulcan config import` copies it into `.vulcan/config.toml` so a vault can stop depending on it. It is not a precedent for runtime reads of other plugin files.

### Inline expressions

Dataview supports inline expressions prefixed with a configurable token (default `=`) that evaluate in the context of the current note:

- **Inline queries:** `` `= this.property` `` — evaluates an expression and renders the result inline
- **`this` context:** Within an inline expression, `this` refers to the current note's metadata (frontmatter + inline fields + `file.*` implicit metadata)

Inline expression evaluation is primarily a rendering concern. For Vulcan's purposes:

- During indexing, detect inline expressions (backtick-delimited text starting with `=`) and store them as metadata so they can be evaluated at query or render time.
- The expression evaluator from the Bases expression language (Phase 4.5) should handle the expression syntax with the addition of the `this` binding and the full DQL function library.
- In CLI output and WebUI rendering, inline expressions can be evaluated and substituted or displayed as-is with a diagnostic note.

### DataviewJS

Dataview also supports JavaScript queries in ` ```dataviewjs ` code blocks. These are arbitrary JS programs with access to a Dataview API object (`dv`) that provides methods like `dv.pages()`, `dv.table()`, `dv.list()`, `dv.taskList()`, and direct access to the Dataview index.

DataviewJS runs in the embedded JavaScript runtime, which every build includes. Whether a render runs it is a per-vault and per-render policy (`dataview.enable_dataview_js`, `dataview.render_dataview_js`, trust), not a build option.

**Detection:**
- Detect `dataviewjs` code blocks during parsing and store as block metadata.
- Exclude from FTS indexing (they are code, not content).

**One scope per note.** A note's `DataviewJS` (inline `` `$= …` `` expressions and `dataviewjs` blocks) runs top to bottom in one session, as non-strict global code, the way Dataview's `new Function` evaluation behaves in Obsidian. A plain assignment in one place (`$= test = 3`, or `fmt = (x) => …` in a block) is visible to every later expression and block, so a note can define values and helpers once and use them inline (`$= test + 3`). Each block runs inside its own braces, so its `const`, `let`, and `class` declarations stay local and two blocks may declare the same name, as in Dataview, where each block is a separate function. A block that uses `await` runs as an async function, as Dataview runs every block, so `await dv.io.load()` and CustomJS's `await cJS()` work. CustomJS classes (`[customjs]`, §9.42.2 of the roadmap and `docs/specs/live-documents.md`) load lazily into every session as `customJS.<ClassName>`. Rendering, `dataview inline`, and `dataview eval` all follow this order; `dataview eval --block N` first runs the scripts above block N. Obsidian evaluates the same notes by leaking globals without a guaranteed order, so notes that must render identically there should assign before use in document order.

**Sandboxed evaluation:**
- Use the shared embedded QuickJS runtime ([rquickjs](https://github.com/DelSkayn/rquickjs)); §17c records why it was chosen over Boa and V8.
- Sandbox constraints follow the §17c tiers. DataviewJS blocks run at the configured default tier (`strict` unless changed): indexed vault reads such as `dv.pages()` and `dv.page()` work, raw file reads (`dv.io.load()`, `dv.io.csv()`) and vault writes need `fs`; vault code loads at every tier within the read permissions (`dv.view()` views and their `view.css`, CustomJS classes; `.js` files only, and a view's `.css`), network access needs `net`, and resource limits (timeout, memory, stack) apply at every tier except `none`. No `eval` of external scripts.
- Provide a `dv` API object that proxies to Vulcan's query engine:

  **Query methods:**
  - `dv.pages(source?)` — returns DataArray of page objects matching a DQL FROM source (or all pages)
  - `dv.page(path)` — returns a single page's metadata object
  - `dv.current()` — returns the current note's metadata (`this` equivalent); `dv.currentFilePath` is its path
  - `dv.pagePaths(source?)` — DataArray of the paths `dv.pages(source)` would return
  - The query methods are asynchronous, as in Dataview, and return promises; `vault.query()` is the synchronous equivalent:
  - `dv.query(dql, [file], [settings])` — evaluate DQL, resolve to `{ successful: boolean, value: result | error: string }`, where the result is Dataview's `QueryResult`: `{ type: "list", values, primaryMeaning }` (values are ids, `dataview:list-pair` widgets with `key` and `value`, or bare values), `{ type: "table", headers, values, idMeaning }` (rows as arrays in header order), or `{ type: "task", values }` (tasks shaped as `file.tasks` shapes them). Values are typed as page fields are. `vault.query()` keeps Vulcan's `{ query_type, columns, rows }` result.
  - `dv.tryQuery(dql, [file], [settings])` — like `dv.query()` but rejects on failure and resolves to the result
  - `dv.queryMarkdown(dql, [file], [settings])` — evaluate DQL, resolve to `{ successful, value: markdown | error }`, rendered through `dv.markdownList()`, `dv.markdownTable()`, or `dv.markdownTaskList()` as Dataview does
  - `dv.tryQueryMarkdown(dql, [file], [settings])` — like `dv.queryMarkdown()` but rejects on failure and resolves to the Markdown
  - `dv.execute(dql)` — shorthand: evaluate DQL and render results directly (equivalent to `dv.tryQuery()` + render)
  - `dv.executeJs(code)` — run code as a nested DataviewJS block
  - `dv.evaluate(expression, [context])` — evaluate a Dataview expression whose fields come from `context` and whose `this` is the current page, returning `{ successful, value | error }`; `dv.tryEvaluate()` throws on failure instead

  **Render methods:**
  - `dv.table(headers, rows)` — renders a table (CLI: columnar output; JSON: array-of-objects)
  - `dv.list(items)` — renders a list. In both, dates take the vault's date or date-time format and durations their short text (`2 hours`), as Dataview renders them
  - `dv.taskList(tasks, groupByFile?)` — renders tasks, grouped by file unless `groupByFile` is `false` (Dataview's default); a task whose parent is also listed shows only beneath it
  - `dv.paragraph(text)` — renders text output
  - `dv.header(level, text)` — renders a heading
  - `dv.el(element, text, [attrs])` — generic element output (maps to text in CLI)
  - `dv.span(text)` — inline text output
  - As in Dataview, these four render their content as a value: a string, number, or boolean as Markdown text, `undefined` as nothing, and anything else (null, a date, a duration, a link, a list, an object) as a table cell shows it, lists and objects expanded into nested lists. Such a value arrives as a `value_element` output (`element`, `value`, `text`, `attrs`).
  - As in Dataview, these four return the element they rendered into, which stays in `dv.container`: chained calls such as `dv.paragraph(text).addClass("x")` work, a later change to its text shows, and removing it removes the output. Other changes to it (classes, attributes, children) do not reach the rendered output, which keeps its own form.
  - `dv.container` — the element the block renders into. Scripts get a small DOM: `document.createElement()`, `createTextNode()`, `createDocumentFragment()`, and Obsidian's global and element `createEl()`/`createDiv()`/`createSpan()` helpers, with elements that keep text, classes, attributes, `style`, `dataset`, and children, accept `innerHTML` as raw markup, and answer simple selectors (`div.card`, `#id`). Each node attached to `dv.container` becomes an `html` output at its place among the other outputs, with its HTML as it stands when the script finishes. Markdown keeps that HTML raw, the HTML renderer sanitizes it like raw HTML in notes, and the terminal shows its text. There is no layout or styling, and event listeners never fire.

  **I/O methods:**
  - `dv.io.load(path)` — read a note's content, resolving to a string (read-only, within vault boundary only)
  - `dv.io.csv(path, [originFile])` — load and parse a CSV file, resolving to a DataArray of row objects
  - `dv.io.normalize(path, [originFile])` — resolve a vault-relative path

  **View loading:**
  - `dv.view(name, [input])` — as Dataview: run `name.js`, else `name/view.js`, found as a link from the current note, as a function of `dv` and `input` (wrapped in an async function when it uses `await`, whose return value Dataview drops), returning a promise. A returned value renders; a missing view or a failure shows Dataview's error box in place, while a syntax error fails the block. A `name/view.js` view brings the `view.css` beside it, as Dataview does, as a `<style scope=" ">` in `dv.container`, removed again if the view fails: Markdown keeps it raw for Obsidian, the HTML renderer drops it as it drops a `<style>` written in a note, and the terminal shows nothing for it. Vault-boundary and read-permission enforcement apply.

  **Utility methods:**
  - `dv.date(input)`, `dv.duration(input)` — type constructors matching DQL
  - `dv.compare(a, b)` — Dataview comparison semantics (returns -1, 0, 1)
  - `dv.equal(a, b)` — Dataview equality semantics (returns boolean)
  - `dv.clone(value)` — deep clone a value
  - `dv.markdownTable(headers, rows)`, `dv.markdownList(values)`, `dv.markdownTaskList(tasks)` — render values to Markdown text as Dataview's export does
  - `dv.func` — namespace exposing all DQL built-in functions (e.g., `dv.func.contains()`)
  - `dv.luxon` — expose the Luxon DateTime/Duration API (or Vulcan's equivalent date library)

- **DataArray:** `dv.pages()` and similar methods return DataArray objects — array-like with chainable methods:
  - Standard: `.where(pred)`, `.filter(pred)`, `.map(fn)`, `.flatMap(fn)`, `.sort(key, [dir])`, `.groupBy(key)`, `.unique()`, `.distinct()`, `.limit(n)`, `.slice(start, [end])`, `.concat(other)`, `.indexOf(value)`, `.find(pred)`, `.findIndex(pred)`, `.includes(value)`, `.join(sep)`, `.every(pred)`, `.some(pred)`, `.none(pred)`
  - Dataview-specific: `.sortInPlace(key, [dir])`, `.groupIn(key)` (recursive top-down grouping), `.mutate(fn)` (in-place mutation), `.into(key)` (map to key without flattening), `.expand(fn)` (recursive expansion), `.forEach(fn)`, `.array()` (convert to plain array), `.values` (raw array access)
  - Swizzling: `dataArray.field` auto-maps and flattens (e.g., `dv.pages().file.name` returns DataArray of filenames). Chained swizzling (`array.field.subfield`) maps through nested objects.

- Page objects returned by `dv.pages()` expose the same fields as DQL queries: frontmatter, inline fields, and the full `file.*` namespace.
- Links are Dataview `Link` objects (`path`, `display`, `subpath`, `embed`, `type`, with `markdown()`, `obsidianLink()`, `withDisplay()`, `toFile()`, and the rest of Dataview's methods): `file.link`, `file.outlinks`, `file.inlinks`, list and task `link`/`section`/`outlinks`, and every field value that is a whole `[[wikilink]]`, at any depth. Their paths resolve through the vault's link resolution from the page they appear in, so `dv.page(link)` works; an unresolved target keeps the path as written. `dv.fileLink()`, `dv.sectionLink()`, and `dv.blockLink()` build unresolved links, and `dv.func.link()` a resolved one. A link passed back to Vulcan (render output, writes) becomes its `markdown()` text.
- Dates and durations are typed as Dataview types them: a whole-string field value (frontmatter, inline field, or list and task field such as `due`) that matches Dataview's date grammar (`YYYY-MM[-DD[THH[:mm[:ss[.SSS][zone]]]]]`) is a Luxon-like `DateTime`, and one matching its duration grammar (`3 days`, `1h 30m`, `2 hours, 5 minutes`) a Luxon-like `Duration`; `file.mtime` and `file.ctime` are `DateTime`s too. Both classes cover the commonly used Luxon API (`plus`/`minus` with calendar-aware months, `diff`, `startOf`/`endOf`, `toFormat`, `shiftTo`, `normalize`, `as`, `toHuman`, `toISO`, and so on) with English names. As in Dataview, a `DateTime` keeps its wall-clock time and a zone: the local zone (`[dataview] timezone`, else the device's), or the one written after the seconds (`Z`, `+05:00`, `[Europe/Berlin]`). `zoneName`, `offset`, `isInDST`, `setZone()` (with `keepLocalTime`), `toUTC()`, `toLocal()`, the offset in `toISO()`, and the instant in `toMillis()` and comparisons all follow the zone; `DateTime.now()`, `dv.date("today")`, and `file.mtime`/`file.ctime` read the local clock, and `file.mday`/`file.cday` are local days. Calendar units in `plus` move the wall clock and time units the instant, so `plus({ hours: 1 })` crosses a daylight-saving change as Luxon does. Values handed to Vulcan's evaluator (`dv.func.*`, outputs) carry the wall clock. `dv.parse()` applies Dataview's inline-field grammar, `dv.literal()` its frontmatter typing, `dv.duration()` returns `null` for text it cannot read, and `dv.evaluate()` results are typed the same way as page fields.
- Page objects hold their keys in Dataview's order: `file`, then frontmatter keys as written, list-item fields, and the other inline fields in document order (the scan stores each note's key order beside its sorted properties JSON), then each field's Dataview canonical name (`Project Status` → `project-status`, emoji kept) unless a field already has that name; fields that share a canonical name pool their values in that order.
- `file.lists` and `file.tasks` items are shaped as Dataview serializes them: `symbol`, `link`, `section`, `text`, `tags`, 0-based `line`, `lineCount`, `list` (the line the list starts on), `outlinks`, `path`, `children`, `task`, `annotated`, Obsidian's `position` (UTF-16 line, column, and offset), `parent` and `blockId` only when present, and the deprecated `subtasks`, `real`, and `header` aliases; the item's own fields follow without overriding those keys. Tasks add `status`, `checked`, `completed`, `fullyCompleted`, and `created`/`due`/`completion`/`start`/`scheduled` when set, and carry no page fields. As in Dataview, a page's items are shared objects: an item's `children` (and `subtasks`) are the page's `file.lists` entries themselves, and `file.tasks` holds the same objects as the task entries of `file.lists`. Pages from `dv.pages()` and `dv.page()` are lazy: their `file.lists`, `file.tasks`, links, and tags load on first read. A page's list items arrive from Rust once, with children as indexes, and each is revived the first time `lists` or `tasks` needs it, so reading only `file.tasks` revives only the tasks and what they contain. DQL `TASK` rows also carry the page's fields, as Dataview's task rows do, plus status metadata.
- `file.etags` and `file.tags` carry `#` as in Dataview, body tags before frontmatter tags (frontmatter `tags`/`tag` strings split on commas and spaces), and `file.tags` lists each tag's parents after it (`#a/b`, `#a`). This shaping is DataviewJS-only; DQL and Bases keep the shared `file.*` resolver's tags.
- A promise rejected with no handler fails the evaluation with its error once pending jobs have run, where Obsidian would only log it to the console.
- `tests/fixtures/vaults/dataview-probe/` holds a note that reports the types and shapes Dataview gives scripts; `tests/fixtures/dataview-probe-obsidian.json` is its output in Obsidian, and a test compares Vulcan's output against it with the remaining divergences listed.
- CLI surface: `vulcan dataview eval <file> [--block <n>]` evaluates DataviewJS blocks; `vulcan dataview query-js <js-string>` evaluates a JS snippet directly.

### Relationship to existing query surfaces

Dataview support reinforces the design direction in §12 (Bases: Query model beyond version 1):

| Frontend | Purpose | Format |
|----------|---------|--------|
| CLI flags | Ad hoc one-liner queries | `--where`, `--sort`, `--fields` |
| JSON API | Agent and automation queries | Structured JSON payloads |
| Bases (`.base`) | Saved views and reports | YAML files |
| DQL (code blocks) | Inline dynamic queries in notes | ` ```dataview ` blocks |
| Inline expressions | Per-note computed values | `` `= expr` `` |

All five share the same filter and expression evaluation engine and run against the same cache tables. CLI flags, the JSON API, and Bases compile to `QueryAst`; DQL compiles to its own pipeline plan over the same engine (see *Recommended DQL implementation*); inline expressions are single expressions evaluated with a `this` binding, not queries. The difference is where the query is authored (CLI, API, file, or note body) and how results are rendered.

### Integration with native capabilities and compatibility adapters

The Dataview foundation in §12b is one compatibility surface over shared query, expression, property, and task capabilities. Subsequent integrations should reuse those native layers rather than making Dataview the owner of otherwise general semantics. Cross-references:

- **Templater (Roadmap 9.9):** Templater's `<% %>` tags contain JavaScript expressions, not Dataview expressions. Vulcan evaluates a native subset (literals and `tp.*` property paths and calls) in Rust and hands any template with another expression to the QuickJS runtime. The DataviewJS sandbox (§12b DataviewJS) provides the JS runtime for Templater's `<%* %>` execution commands and `tp.web`/user script features. Native `tp.date`, `tp.file`, `tp.frontmatter` modules are implemented in Rust without the JS runtime.

- **Tasks plugin (Roadmap 9.10):** The Tasks adapter extends the task extraction from §12b (Task metadata) with a separate Tasks DSL parser for `` ```tasks `` query blocks. The Tasks plugin emoji shorthand (📅, ⏳, 🔁, etc.) is already parsed by §12b's task extraction. Recurrence (RRULE), dependencies, priorities, and custom statuses belong to Vulcan's shared task domain and are queryable through canonical queries, DQL, and the Tasks DSL.

- **Kanban (Roadmap 9.11):** The native board model builds on list item extraction (§12b List item extraction); the Kanban adapter maps heading-based columns, card items, and settings into it. Card inline fields use the same property type inference rules.

- **TaskNotes (Roadmap 9.15):** TaskNotes files and settings adapt into Vulcan's primary task model. They share the property query infrastructure from §9 and §12, while their Bases views use the same canonical filter/sort/group/formula pipeline.

- **Periodic notes (Roadmap 9.16):** Periodic note configuration supplies the first `file.day` source (§12b `file.*` namespace), so a note in a configured daily/weekly/monthly folder resolves to its period date even when its filename format is not ISO.

## 13. Language and framework recommendations

### Primary recommendation: Rust

Why Rust:

- Strong fit for a single-binary cross-platform CLI.
- Good control over parsing, indexing, and performance-sensitive text processing.
- Excellent ergonomics for embedding SQLite through `rusqlite`.
- Mature CLI ergonomics through `clap`.
- A reasonable path to file watching and efficient concurrency.

Suggested Rust stack:

- `clap` for CLI structure (`vulcan-cli`)
- `rusqlite` with `bundled` feature for SQLite access (`vulcan-core`)
- `notify` for file watching (`vulcan-core`)
- `pulldown-cmark` with `ENABLE_WIKILINKS` and `ENABLE_GFM`, plus a small Obsidian semantic pass for callouts, embeds, and rewrite-relevant token classification (`vulcan-core`)
- `serde` / `yaml_serde` / `toml` for structured parsing (`vulcan-core`)
- `ulid` for stable internal identifiers (`vulcan-core`)
- `reqwest` for HTTP embedding provider (`vulcan-embed`)
- `sqlite-vec` loaded as an extension behind a local trait or adapter (`vulcan-embed`)
- `blake3` for content hashing (`vulcan-core`)

### Historical alternative: Go

*Kept for context; the Rust implementation is committed.*
Choose Go only if delivery speed and implementation simplicity matter more than maximum parsing control.

Do not start with TypeScript unless sharing code with an Obsidian plugin ecosystem is a hard requirement; native packaging and high-volume text processing are generally better served by Rust or Go for this tool.

## 14. Vault configuration scope

Vulcan must work on any directory of Markdown files, whether or not it is an Obsidian vault. The `.obsidian` directory and its configuration files are entirely optional. When present, they improve link resolution fidelity and property typing; when absent, the tool operates with sensible defaults and vault-local configuration in `.vulcan/config.toml`, with optional device-local overrides in `.vulcan/config.local.toml`.

### `.vulcan/config.toml` (shared vault config)

This is Vulcan's primary configuration file, stored in the `.vulcan/` directory alongside the cache database. It is intended to travel with the vault and controls shared vault-scoped settings:

- Chunking strategy, target size, overlap
- Embedding provider (base URL, API key reference, model name)
- Link path interpretation and generation defaults (shortest-path, relative, or absolute) when no `.obsidian/app.json` is present; name and alias fallback always applies
- Whether to prefer wikilink or Markdown-link syntax for generated links
- Attachment folder path override
- Folder-note placement and filename template (`[folder_notes]`), interpreted exactly rather than auto-detected during normal operation
- Automatic cache refresh policy for cache-backed commands (`[scan]`)
- Template default date/time formats for `{{date}}` / `{{time}}` (`[templates]`)
- Current static permission profiles and, after Phase 17, the configured authorization-object namespace and portable capability/role templates. Phase 17 identities, groups, roots, issued grants, revocations, policies, public credential metadata, and durable audit records are canonical vault objects; only secret and ephemeral authentication material remains device-local.
- Synchronization settings shared by every device, such as `sync.branch_pull`.
- Implemented named Outline content-route topology/policy (`[integrations.routes.<name>]`) plus future connector-neutral profiles and route extensions

Configuration sections and keys are named after native Vulcan capabilities, not the plugin that originally inspired them. For example, generated navigation, typed relationships, asset localization, and language checking receive capability-oriented sections even when a Waypoint, Wikilink Types, Local Images Plus, or LanguageTool importer seeds them. Importers translate reviewed source settings explicitly, apply only source fields that are actually present and valid, report ignored, incompatible, or lossy mappings without blocking valid sibling fields, and never make the source plugin configuration a second runtime authority.

### `.vulcan/config.local.toml` (optional device-local override)

This file is loaded after `.vulcan/config.toml` and may override device-local Vulcan settings. It is intended for concerns such as endpoint URLs, API key environment variable names, connector executable paths, auto-refresh preferences, or editor-adjacent workflow tuning that should not be synced back into the shared vault config. Repository identity and structure settings such as `[folder_notes]` remain shared-only and local attempts to override them are diagnosed and ignored. Credential values never belong in either shared or local TOML when an environment variable or device secret store can supply them; configuration holds only structured references resolved through the device-local `SecretStore` designed in `docs/specs/device-key-custody.md`. Git-backed sync excludes this file from captured trees and worktree verification independently of user ignore rules.

The default `.vulcan/.gitignore` ignores everything under `.vulcan/` except `config.toml`, saved report definitions (`reports/*.toml`), and `.vulcan/templates/`, so `config.local.toml`, `cache.db`, the REPL history, and device-local operational state never travel with the vault while shared templates do. Existing ignore files are never rewritten.

### Configuration precedence

When multiple configuration sources exist, precedence is:

1. `.vulcan/config.local.toml`
2. `.vulcan/config.toml`
3. The frozen legacy `.obsidian` runtime defaults listed below (`app.json`, `types.json`, `templates.json`, `daily-notes.json`, and the listed plugin `data.json` files), which only fill values the Vulcan files leave unset
4. Built-in defaults

This allows users to keep a synced shared config while still overriding any setting locally without modifying the shared file or the Obsidian configuration. Plugin settings otherwise participate only through explicit import; the precedence list does not authorize runtime reads from `.obsidian/plugins/` beyond the frozen legacy set below.

### `.obsidian` configuration files (optional, read-only)

If an `.obsidian` directory is present, the following files are read to provide Obsidian-compatible defaults. All others are ignored.

**Legacy runtime defaults.** Before the import-only rule in §4 was adopted, Vulcan already read a fixed set of settings files at every config load and applied them beneath `.vulcan/config.toml` and `.vulcan/config.local.toml`. That behavior is kept for compatibility, but the set is closed: `.obsidian/app.json`, `types.json`, `templates.json`, `daily-notes.json`, and the plugin `data.json` files for `periodic-notes`, `templater-obsidian`, `quickadd`, `dataview`, `obsidian-tasks-plugin`, `tasknotes`, and `obsidian-kanban`. These files are read-only inputs, only fill values the Vulcan config leaves unset, and report parse problems as config diagnostics. `vulcan config import` freezes their current values into `.vulcan/config.toml` so a vault can stop depending on them. No other plugin file may be added to this list; every new adapter (for example Folder Notes below) is import-only.

**Recognized files:**

- **`.obsidian/app.json`** — Settings that affect link resolution and file handling:
  - `useMarkdownLinks`: whether the vault prefers Markdown-style links over wikilinks (affects rewrite style preservation).
  - `newLinkFormat`: `"shortest"`, `"relative"`, or `"absolute"` — how Obsidian *writes* new links. Vulcan uses it to generate link text during rewrites and to decide which exact interpretation a path-qualified link gets first (vault root for `absolute`, the source folder for `relative`). It does not narrow resolution: Obsidian resolves every link by path, then name, then alias regardless of this setting, so an exact-path miss in `absolute` or `relative` mode falls back to the shortest-path matcher.
  - The shortest-path matcher (`resolver::NameTarget`) is one rule for every surface that resolves Obsidian links: the link index, `doctor`, the editor and LSP, HTML and Markdown renders, exports, move rewrites, and DQL, Bases, and DataviewJS link objects. An exact path wins; otherwise a target with a folder (`[[Projects/Alpha/Notes]]`) names only the files whose path ends with it, a bare target also names files by name, and either names files by alias, all compared case-insensitively. The nearest match by folder wins, and equally near matches are ambiguous everywhere: the index reports them and the other surfaces treat them as unresolved. SilverBullet spaces resolve with their own rules (`[silverbullet]`).
  - `attachmentFolderPath`: where attachments are stored, needed for resolving embed targets.
  - `strictLineBreaks`: affects Markdown rendering semantics, relevant if the tool ever produces rendered output.

- **`.obsidian/types.json`** — Property type assignments (text, number, date, checkbox, etc.). Used to seed the property catalog. Without this file, the tool infers types from observed values but may produce weaker type diagnostics.
- **`.obsidian/templates.json`** — Templates core-plugin settings. Vulcan may read `dateFormat` and `timeFormat` as defaults for Obsidian-compatible template rendering when `.vulcan` does not override them, and may discover the configured `folder` as an additional template source alongside `.vulcan/templates/`.
- **`.obsidian/plugins/folder-notes/data.json`** — Read only by explicit init/config-import workflows to seed `[folder_notes]` from the Folder Notes plugin's `folderNoteName` and `storageLocation`. Runtime folder-note matching never probes this file or guesses from vault contents.

Template insertion into an existing note is a vault mutation, not a cache rewrite. The inserted template is first rendered against the target note context, then any template frontmatter is merged into the target note frontmatter by adding missing keys, preserving existing scalar values, and union-merging list properties such as `tags`.

Template execution on file creation is an explicit, default-off vault mutation. When `templates.trigger_on_file_creation` is enabled, the reusable application workflow runs for notes created through Vulcan and for Markdown create events observed by the explicit `watch` command. An explicit creation template always wins. Otherwise, `trigger_on_file_creation_mode = "folder"` selects the nearest configured ancestor-folder mapping, `"regex"` selects the first matching file rule, and `"none"` only evaluates template commands already present in the new file. Folder and regex templates replace only an otherwise empty note body while preserving and merging frontmatter. Template-source folders and `ignore_folders_on_creation` are excluded, invalid regexes surface as diagnostics, modification events never retrigger creation processing, and watcher-driven execution rechecks read/write permissions before rendering. Templater's older `enable_folder_templates` and `enable_file_templates` settings remain migration fallbacks when no explicit creation mode is configured.

**Low priority but useful:**

- **`.obsidian/bookmarks.json`** — Bookmarked notes, searches, and graphs. Useful for diagnostics and reporting.
- **`.obsidian/graph.json`** — Graph view display settings. Not needed for correctness.

**Explicitly ignored:**

- Community plugin configuration directories without a registered explicit importer. Supported importers are opt-in setup/migration inputs, never runtime authorities.
- Theme and appearance files (`.obsidian/themes/`, `appearance.json`).
- Workspace and layout files (`workspace.json`, `workspaces.json`).
- Hotkey configuration (`hotkeys.json`).

### Default behavior without `.obsidian`

When no `.obsidian` directory exists and neither `.vulcan/config.toml` nor `.vulcan/config.local.toml` has explicit overrides:

- Link resolution: shortest-path matching (Obsidian's default)
- Link style: wikilinks
- Attachment folder: vault root
- Property types: inferred from observed values
- Strict line breaks: disabled
- Automatic cache refresh: blocking before one-shot cache-backed commands, background on `browse`
- Folder notes: `inside` placement with the exact `{{folder_name}}` filename template

## 15. Operational and schema recommendations

### Schema guidance
- Use stable ids internally; never rely on path text as the sole join key.
- Record `schema_version`, `parser_version`, `embedding_version`, and `extraction_version`.
- Keep enough diagnostics to explain cache state to the user.
- Build explicit repair commands such as `scan`, `reindex`, `verify`, and `doctor`.
- Treat the database as disposable; never require the user to preserve it across incompatible versions. The one expensive exception is embeddings, which cost provider time or money to recompute. Prefer additive migrations for vector tables so embeddings survive unrelated schema changes; when a breaking rebuild is unavoidable, call out the re-embedding cost in the release notes. Keying stored vectors by chunk content hash plus model identity, so that a rebuild could reuse them, is a candidate improvement rather than current behavior.

### Schema migration strategy

Use SQLite's `user_version` pragma to track the database schema version. On startup, read `PRAGMA user_version` and compare it to the application's expected schema version.

- **Additive migrations** (new tables, new columns with defaults, new indexes): apply a forward migration function and increment `user_version`. These are lightweight and preserve existing data, including expensive artifacts like embeddings.
- **Breaking migrations** (column type changes, table restructuring, semantic changes to existing columns): drop and rebuild the cache from the vault. Since the cache is fully derived from disk, a rebuild is always correct and avoids the complexity of data-transforming migrations.
- Migration functions should be registered in an ordered list keyed by version number. On startup, apply all migrations between the current `user_version` and the target version sequentially within a transaction.
- If `user_version` is higher than the application expects (downgrade scenario), refuse to open the database and advise the user to rebuild.
- Always set `PRAGMA user_version = N` at the end of a successful migration transaction.

### CLI UX for humans and agents
The CLI should be designed for both direct human use and reliable agent invocation. These are related but not identical goals: human UX benefits from discoverability and convenience, while agent UX benefits from predictability, machine readability, and strong input validation. This section follows the same core framing argued by Justin Poehnelt: human DX and agent DX are orthogonal enough that the raw, predictable, machine-oriented path must be designed deliberately rather than treated as an afterthought.[12]

Recommended guidance:

- Keep a raw structured-input path as a first-class interface for every complex operation. Convenience flags are useful for humans, but nested actions such as Bases evaluation, structured moves, batch rewrites, or vector indexing options should also accept a single JSON payload that maps directly to the internal request model.
- Make machine-readable output a stable product surface, not a debug mode. Support `--output json` on all commands, and prefer line-delimited JSON for streamed or paginated output so agents can process results incrementally.
- Make the CLI self-describing at runtime. Add a command such as `describe`, `schema`, or `help --json` so an agent can inspect accepted parameters, payload shape, defaults, mutability, and output schema without relying on stale external documentation.
- Keep human-facing defaults pleasant, but make non-interactive behavior deterministic. Avoid prose-heavy output, spinner-only progress, or prompts that appear unexpectedly when stdout is not a TTY.
- Treat interactive pickers as TTY-only conveniences, not required control flow. Missing or ambiguous note-like arguments may trigger a built-in fuzzy selector with preview when the session is interactive, but the same command must fail deterministically in non-interactive mode and when `--output json` is active.
- Generate Bash, Fish, and Zsh completions with runtime candidates for vault resources and configured identifiers. Any command that lists a reusable named object—such as a publication profile, export profile, route, permission profile, saved report, template, plugin, alias, or skill—should also complete that identifier wherever the CLI accepts it, including option values.
- Expose response-shaping controls for context discipline. Commands that list notes, links, diagnostics, or search hits should support field selection, limits, and streaming pagination so agents do not need to ingest large blobs of irrelevant text.
- Treat all agent-provided input as untrusted. Validate and reject path traversal, control characters, embedded query fragments in identifiers, malformed percent-encoding, and other inputs that indicate hallucinated or adversarial arguments.
- Add `--dry-run` anywhere a command mutates the vault or cache. Move, rename, rewrite, delete, repair, and migration-style operations should be previewable before they execute.
- Separate trusted metadata from untrusted note content in outputs. When returning note bodies, snippets, or search results to an agent, clearly distinguish raw vault content from CLI-generated diagnostics so prompt-like text inside notes is not confused for instructions from the tool itself.
- Ship agent-oriented context alongside normal `--help`. A `CONTEXT.md`, `AGENTS.md`, or skill files should document invariants such as “prefer field selection,” “use dry-run before mutations,” and “confirm destructive actions.”

### Recommended commands
- `scan`
- `search`
- `backlinks`
- `links`
- `move`
- `doctor`
- `bases eval`
- `vectors index`
- `vectors neighbors`
- `cluster`

The `doctor` command should be treated as a first-class product feature, not an afterthought. It should report unresolved links, ambiguous aliases, parse failures, stale index rows, type inconsistencies, and unsupported Bases constructs.

## 16. Performance considerations

Important performance principles:

- Parse only changed files, but make full rebuilds cheap and reliable.
- Chunk lazily but deterministically.
- Use batch transactions for indexing.
- Avoid over-normalizing cold data.
- Materialize only the projections that materially improve query plans.
- Keep link resolution and property coercion deterministic so cache churn stays low.

JSONB can be attractive for canonical property storage in SQLite because current SQLite versions support storing JSON in a binary form that avoids repeated parse/render overhead and usually consumes slightly less space.[9]

Be conservative with generated columns and expression indexes. They are useful for stable scalar derivations, but they are not a substitute for explicit side tables when dealing with array membership, multivalue properties, or other many-to-one indexing problems. SQLite’s JSON functions include table-valued functions such as `json_each` / `json_tree`, but these are not a good foundation for every hot-path property query.[9][10][11]

## 17. Known limitations and design constraints

The implementation agent should explicitly accept these constraints:

- Perfect parity with all Obsidian plugins is not feasible.
- Some vault semantics will remain app-specific or plugin-specific.
- Property types are inconsistent across real vaults and must be handled leniently.
- `sqlite-vec` may change before v1, so backend isolation is mandatory.
- FTS and vector search require careful synchronization; both are derived indexes, not source data.
- File system notifications are imperfect and platform-dependent, so reconciliation scans are not optional.

The product should fail loud, explain clearly, and repair cheaply.

## 17b. CLI command hierarchy and agent tool surface

The CLI serves three audiences simultaneously: human users in the terminal, external agent runtimes such as `pi` using Vulcan as a tool provider, and any future Vulcan-native assistant that may be built later. The design must satisfy all three.

### Command hierarchy

Commands are organized into a two-level hierarchy using clap nested subcommand enums. The 9.18 redesign was a pre-alpha clean break: the old flat command names were removed without aliases. Since then, a renamed command or tool may keep a hidden compatibility alias (for example `sync devices remove` for `prune-backup`). MCP tool names follow the 9.43 clean break instead (`docs/specs/mcp.md`). Such aliases are undocumented in help, map to exactly the new behavior, and are listed in the changelog.

**Grouping principles:**
- **`note`** groups single-note CRUD operations (get, set, create, append, patch) and single-note inspection (doctor, links, backlinks, diff). These are the primary tools for AI integrations.
- **`refactor`** groups cross-vault mutations (rename-*, merge-tags, rewrite, move, link-mentions, suggest). These are high-impact operations that benefit from `--dry-run`.
- **`query`** and **`search`** remain top-level as the primary multi-note read operations. `query` is structural (metadata/properties), `search` is content-oriented (full-text/regex).
- **`daily`** is top-level for ergonomics (frequent human use). It extends the periodic notes infrastructure (9.16) with structured event parsing.
- **`web`**, **`git`**, **`run`**, **`help`** are top-level groups for external data, git ops, JS runtime, and documentation respectively.

**Output contracts:** Every command supports `--output json` for machine consumption. The `describe` command provides runtime-discoverable schema for all commands and their arguments. The `query` command adds `--format table|paths|detail|count` for output shape control.

### Tool exposure model (external runtimes and future native assistants)

The CLI's tool surface is designed for gradual discovery rather than loading all tool definitions upfront. This keeps context budgets manageable while making the full command surface accessible.

**Core tools (always in the runtime's initial prompt, ~10):** The initial prompt for an external runtime such as `pi` should include full schemas for the most frequently used commands: `note get`, `note outline`, `note create`, `note set`, `note append`, `note patch`, `note update`, `note unset`, `search`, `query`, and `inbox`. These cover the vast majority of vault interactions. MCP exposes the same operations under snake_case tool names (for example `note_get` and `note_patch`); see *MCP-specific discovery boundary* for how the profile decides which MCP tools are listed.

For generic MCP clients, the stable read/navigation surface also includes a compact high-level `daily` tool. It owns `latest`, `today`, `show`, `list`, and `range` operations; `latest` returns the newest existing note from the configured daily-note convention and can include content in one response. Common navigation must not depend on a host honoring dynamic tool-list changes.

**Discovery commands (always available on the CLI):**
- **`describe`** — returns a compact listing of all commands with one-line descriptions. Cheap to call, gives the LLM a map of what exists.
- **`help <command>`** — returns the full schema for a specific command: parameters, types, defaults, examples. The LLM reads this right before calling an unfamiliar tool.
- **`run`** — executes JavaScript in the sandboxed QuickJS runtime with the full vault API. Serves as an escape hatch for complex multi-step operations.
- **`skill list`** — returns all available skills with names and descriptions.
- **`skill get <name>`** — returns the full skill content (prompt, tool list, examples, patterns).

Over MCP, discovery goes through the `status` tool and through `resources` and `prompts` rather than these commands; MCP currently has no JavaScript escape-hatch tool.

**Gradual discovery flow:** When the LLM needs to do something not covered by core tools, it calls `describe` to see what's available, then `help("graph path")` to get the full parameter schema, then calls the tool by name. This mirrors how humans use a CLI: know the basics, run `--help` when you need something else, write a script when it gets complex.

**All tools callable by name:** Discovered tools don't need to be "loaded" — the agent dispatches by command name regardless. The schema just isn't in the initial prompt to save context budget. A strong model discovers and uses advanced tools fluidly; a weaker model sticks to core tools plus `run` and still gets work done.

### Skills as executable knowledge

Skills serve double duty: they teach external runtimes how to use Vulcan effectively, and any future native assistant should consume the same files rather than invent a second prompt/skill system. The prompt includes a skill directory (names + one-line descriptions) so the LLM knows what knowledge is available.

**Default skills shipped with Vulcan** (standard library):
- **note-operations** — reading, creating, editing notes; `note outline`, semantic `note get` selectors, frontmatter conventions, `note patch` safety
- **vault-query** — query DSL, filter expressions, property operators, `search` vs `query` guidance
- **js-api-guide** — vault JS API patterns, `vault.note()`, semantic note outlining/partial reads, `vault.query()`, collection chains, `vault.transaction()`
- **skill-creator** — skill authoring and review, projected skill command metadata, direct script shebangs, schemas, sandboxing, permissions, and validation
- **graph-exploration** — links, backlinks, graph paths, hubs, dead ends, when to use graph vs search
- **link-curation** — ambiguous links, weak links, orphan notes, alias/tag cleanup, and suggested graph repairs
- **daily-notes** — periodic note workflow, appending entries, reviewing date ranges, event syntax
- **properties-and-tags** — metadata management, property types, tag conventions, querying by metadata
- **refactoring** — rename, merge tags, rewrite, move — always `--dry-run` first, safety patterns
- **web-research** — `web search`, `web fetch`, article extraction, combining web + vault content
- **git-workflow** — checking changes, committing, reviewing diffs, auto-commit behavior
- **task-management** — task syntax, querying tasks, creating/completing, priorities
- **configuration-and-permissions** — config inspection, profiles, sandboxing, trust, and access-control troubleshooting
- **mcp-setup** — MCP server setup, ChatGPT remote connectors, OAuth/IndieAuth, and tool and resource visibility
- **index-maintenance** — scanning, reindexing, cache verification, vector index checks, and stale-index repair
- **dataview-and-bases** — Dataview, DataviewJS, Bases, `.base` views, formulas, and compatibility debugging
- **templates-and-capture** — templates, inbox capture, QuickAdd/Templater compatibility, and note scaffolding
- **publishing-and-export** — static sites, render/export/package workflows, publish filters, and diagnostics
- **plugin-authoring** — JavaScript lifecycle plugins, event hooks, plugin trust, and plugin-vs-skill decisions
- **diagnostics-and-repair** — health checks, parser diagnostics, broken links, cache repair, and safe investigation flows
- **conversation-export** — external assistant transcript conversion into stable vault Markdown

Bundled skill packages carry `metadata.vulcan.managed: true`. Reinstalling agent assets refreshes
only packages that retain this marker; an unmarked same-name directory is user-owned and preserved
as a whole. Removing the marker is the explicit customization opt-out. A targeted reset may replace
and re-enroll one bundled skill. Root `AGENTS.md`, prompts, and example skills remain create-only
scaffolds rather than managed packages.

Each skill includes: when to use it, core patterns with examples, common mistakes to avoid, and example interactions (input → tool calls → result). The "common mistakes" section encodes knowledge that otherwise takes multiple failed tool calls to learn.

### External harness support

For LLM harnesses and external runtimes that use Vulcan as a tool provider (Claude Code via CLAUDE.md/AGENTS.md, Codex, Gemini CLI, `pi`, etc.):

- **`describe --format mcp|openai-tools|json-schema`** — exports tool definitions in standard formats for direct integration with harness tool-calling protocols.
- **`help --output json <command>`** — structured help output that a harness can parse to build tool definitions dynamically.
- **Vault AGENTS.md template** — shipped with Vulcan and optionally written on `vulcan init` or `vulcan agent install`. Teaches external harnesses: available commands, conventions, what not to do, and points to the skills directory for reference material.
- **Consistent JSON error output** — all commands return structured errors in JSON mode (`{"error": "...", "code": "..."}`) rather than unstructured stderr text.

The default skills serve external runtimes directly — Claude Code, Codex, Gemini CLI, or a `pi` adapter reads `.agents/skills/js-api-guide/SKILL.md` and learns the vault JS API. If a native assistant is added later, it should use `skill_get("js-api-guide")` to consume the same material.

### MCP-specific discovery boundary

The CLI/harness pattern above does **not** map 1:1 onto generic MCP clients.

- A subprocess-style harness can preload `AGENTS.md`, enumerate `.agents/skills/`, and decide which subset of tools to register before the model sees anything.
- A generic MCP client usually receives only what the server exposes over the protocol. It cannot be assumed to have out-of-band access to Vulcan skills, command docs, or local helper files.

That means Vulcan should treat MCP as a **server-native discovery surface**, not just as "the CLI tool list over JSON-RPC". In practice:

- The MCP server speaks the stateless **2026-07-28** revision (each request carries its version, client capabilities and client information in `_meta`; `server/discover` describes the server) and, for clients that open with `initialize`, **2025-11-25** and **2025-06-18**. Its core keeps no connection state: a thin legacy adapter remembers only what a 2025 client negotiated. It advertises `tools`, `resources`, `prompts`, and `completions`, with stdio remaining the default local transport and `vulcan mcp --transport http` exposing the same registry over Streamable HTTP for networked clients.
- MCP `tools` come from an explicit, curated registry, and the permission profile alone decides which of them a connection sees: every tool it allows, nothing else (tool packs were removed in 9.43; `docs/specs/mcp.md`). Clients do the context work with deferred loading and tool search. Admin tools (index, config, graph, link suggestions, changesets, sync) are listed only to profiles that opt into them with `admin_tools`, so everyday agents see a shorter list. Interactive/TUI/editor/desktop-launch commands are CLI affordances, not MCP tools, and `vulcan describe --format mcp` should reuse the same registry so export and live exposure do not drift.
- Tool calls should return `structuredContent` plus a text fallback, with JSON-RPC protocol failures kept separate from `isError` tool failures. Large payloads should be referenceable via stable `vulcan://...` resource URIs instead of being forced into one opaque text blob.
- Command help, `AGENTS.md`, skills, and similar reference material should be exposed over MCP `resources`, because generic MCP clients cannot rely on injected skills or out-of-band files.
- Reusable workflow starters should be stored as prompt files in the vault's configured prompts folder and exposed through MCP `prompts`, not hidden in a server-only prompt catalog. Prompt and resource list changes should surface through the corresponding MCP notifications.
- Progressive disclosure for MCP should come from protocol-visible discovery primitives (`resources`, `prompts`, targeted help, and permission-filtered completion), not from assuming the host preloads a curated system prompt.
- MCP initialization carries a short routing hierarchy: domain operation, exact note read, structured query, full-text search, then semantic/general fallback. Query tools apply bounded defaults and compact projections so an omitted limit cannot dump the vault.
- The tool list never changes as a side effect of a request (MCP 2026-07-28 forbids it); it changes only when the vault's custom tools, trust, or the caller's profile do.
- MCP list/query results use row limits and compact projections. Every result carries `structuredContent` and its compact JSON as text; a long note returns its first 64 KiB and links `vulcan://note/{path}` for the rest, a stable resource rather than a per-session store. Tool errors carry a stable `error.code` (`invalid_argument`, `not_found`, `conflict`, `permission_denied`, `index_missing`, ...), and argument problems are tool errors the model can correct, not protocol errors.
- The shared MCP registry and dispatcher live in `vulcan-app`; HTTP/OAuth hosting lives in `vulcan-daemon`. Foreground CLI hosting and resident daemon listeners reuse that implementation. Local stdio remains daemon-independent.

Named remote definitions are device-global and may expose several registered vaults through one
URL, with separate ceilings/defaults/packs per vault. IndieAuth authenticates the approving human;
Vulcan consent binds each connection and session to one selected vault and an attenuated profile.
Requests and refreshes revalidate current policy, and used narrower grants cannot regain authority
without fresh consent. These implemented device-local grants are separate from the future
vault-canonical capability model in §4.3. Issuer keys and confidential client secrets use
`vulcan-secrets` references with protected-file custody and fingerprint receipts; migration and
recovery never silently rotate established credentials. Durable hosted-write status supports
investigation after a timeout, independently of Git auto-commit. See the
[remote operations guide](guide/mcp-remotes.md) and
[acceptance record](specs/named-mcp-acceptance.md).

This keeps the subprocess harness story and the MCP story aligned in spirit while acknowledging that they have different discovery constraints.

### Graph intelligence surfaces

Graph queries expose whether each edge was extracted directly from vault Markdown or inferred by Vulcan workflows. Extracted links use `confidence = EXTRACTED` and score `1.0`; accepted composite link suggestions insert cache-local `INFERRED` edges with the accepted suggestion score. This keeps the vault as source of truth while allowing graph algorithms, MCP clients, and JSON exports to distinguish found structure from curated recommendations.

`graph communities` detects dense note clusters from the resolved link graph without requiring embeddings. Community reports include labels from shared tags, cohesion, top internal nodes, boundary notes, bridge candidates, and orphan-to-community hints. `suggest links` builds a ranked queue from graph proximity, text mentions, tag overlap, and community boundaries; accepted suggestions become inferred graph edges and rejected pairs are deprioritized on later runs. Those decisions are user curation, not derived data: they are written to device-local operational state (`link-suggestion-feedback.json` under the vault's operational state directory), keyed by vault-relative path pair and updated when a rename keeps document identity. After each scan that changes the cache, including a full rebuild, the decisions are projected back into the rebuildable `link_suggestions` rows and `INFERRED` links. A corrupt or unsupported feedback file fails the scan with its path rather than silently discarding curation.

Agent Skills-compatible `SKILL.md` files may declare Vulcan command metadata under `metadata.vulcan.commands`. The `skill` command group lists, shows, validates, and reports those command declarations so external harnesses can discover executable skill knowledge without preloading every skill body.

### Single-note CRUD design

The `note` command group fills the gap of having no way to read or write individual note content from the CLI. Key design decisions:

- **`note outline` + `note get`** replace `cat | grep | head | tail` for notes. Agents can inspect semantic section ids first, then read by `--section`, `--heading`, `--block-ref`, `--lines`, `--match`, `--context`, `--no-frontmatter`, and `--raw` with consistent JSON metadata and continuation hints.
- **`note patch`** fails on multiple matches by default (safety against unintended bulk edits). `--all` opts into replacing all occurrences, while `--section`, `--heading`, `--block-ref`, and `--lines` narrow the replacement to one semantic region before matching. This reuses the `bulk_replace` infrastructure.
- **Search hit follow-up** uses the same note-structure layer: JSON search hits include `section_id` and absolute `line_spans` so agents can move from discovery to a precise `note get`/`note patch` call without re-reading the whole note.
- **`--check`** on write commands runs doctor-like diagnostics after writing. Non-blocking (writes succeed, warnings printed to stderr).

### Regex support

Both `query` (where predicates) and `search` (content) gain regex support via the `regex` crate:
- Query: `from notes where file.name matches "^\d{4}-\d{2}-\d{2}"` — structural metadata filtering
- Search: `vulcan search --regex <pattern>` — content grep with context

### Daily note events

Daily notes can contain structured event syntax under a configurable heading (e.g., `## Schedule`). Events are parsed during `scan` and stored in an `events` cache table, queryable via `daily list`, the JS API (`vault.events()`), and future calendar UI. Event syntax: `- [time[-end]] title [@key(value)...] [#tag...]`. The parser is lenient — non-matching lines are regular list items.

## 17c. JavaScript runtime architecture

The JS runtime (rquickjs/QuickJS) serves three purposes: DataviewJS compatibility (9.8.8), general vault scripting (`vulcan run`), and an interactive REPL (`vulcan run` with no args).

### Engine choice: rquickjs (QuickJS)

Selected over Boa (pure Rust) and deno_core (V8) based on:
- **Binary size:** ~300KB vs ~15MB (Boa) vs ~40MB (V8). Critical for a CLI tool.
- **Startup:** <300µs. No JIT warmup penalty on short-lived scripts.
- **Sandboxing:** Built-in `set_memory_limit()`, `set_max_stack_size()`, `set_interrupt_handler()`. No default I/O — you expose exactly what you choose.
- **ES2023 compliance:** Near 100% of Test262. Sufficient for vault automation scripts.
- **Production-proven:** Used by Svix, who migrated from V8 for exactly this use case (short-lived script execution).

### Sandbox levels

| Level | Read indexed vault data | Read raw vault files | Write vault | Network | Resource limits |
|-------|-------------------------|----------------------|-------------|---------|-----------------|
| `strict` (default) | Yes | No | No | No | Yes |
| `fs` | Yes | Yes | Yes | No | Yes |
| `net` | Yes | Yes | Yes | Yes | Yes |
| `none` | Yes | Yes | Yes | Yes | No |

Indexed reads are cache-backed APIs such as `dv.pages()`, `vault.notes()`, and queries. Raw file reads (`dv.io.load()`, `dv.io.csv()`, `vault.note().read()`) require `fs`. Permission profiles still restrict paths, network origins, and host execution at every level; `docs/guide/sandbox.md` is the user-facing reference.

Resource limits: configurable memory cap (default 64MB), stack limit (default 256KB), CPU timeout via interrupt handler.

### API design

The JS API binds directly to vulcan-core structs (not CLI wrappers). The `vault` global object exposes note objects with rich properties (frontmatter, tags, headings, blocks, tasks, links), graph traversal, collection operations with chainable `.where().sortBy().limit()`, vector/semantic queries, and daily note/event access. Write operations are gated by sandbox level. `vault.transaction()` provides atomic batch mutations.

### REPL

`vulcan run` with no args drops into an interactive REPL with persistent context, tab completion for API namespaces, multi-line input, pretty-printed results, and `help(obj)` for inline API documentation. History persists in `.vulcan/repl_history`.

## 17d. Web tools and external data

Web search and fetch capabilities serve AI integrations and the JS runtime. Search uses a pluggable `SearchBackend` trait (Kagi first). Fetch supports multiple output modes (markdown, HTML, raw); markdown mode uses `rs-trafilatura` main-content extraction and surfaces an explicit error when no readable main content can be extracted.

Reusable web workflows such as asset localization, title enrichment, archival, publication, and connector pulls should share normalized request policy, SSRF protection, redirect validation, response limits, redaction, and credential handling rather than constructing independent HTTP clients. Public unauthenticated fetch is the default. Authenticated fetch requires an explicit named credential profile or per-invocation credential source and must re-authorize every redirect origin.

Credential profiles may reference static header/cookie secrets through the versioned device-local `SecretStore` in `docs/specs/device-key-custody.md` or an environment variable; they must not invent provider-specific locators or automatic fallback. A device-local browser-cookie source may additionally name a supported browser and profile, but using it is a distinct high-risk permission: it is opt-in, origin/domain-scoped, and never an automatic fallback after a public request fails. Browser cookie values are decrypted only for the operation, filtered using browser-equivalent host/path/secure/expiry rules plus the configured allowlist, redacted from all output, and never written to notes, shared config, durable workflow state, cache rows, diagnostics, or logs. Profile selectors and structured secret references may live in `config.local.toml`; cookie values may not.

Planning and `--dry-run` must not read or decrypt browser cookies, issue authenticated requests, or imply that remote access will succeed. Execution reports disclose that a credential source was used and which origins were authorized without exposing secret material. Permission profiles distinguish ordinary network access, credential use, and browser-cookie access so CLI, daemon, MCP, JavaScript, and assistant entrypoints enforce the same policy.

## 17e. Deferred native chat integrations

Current recommendation: do not build in-process Telegram, Discord, Matrix, or similar chat adapters as part of the current Phase 9 critical path. Use an external runtime for the conversation loop and keep Vulcan focused on the durable parts of the system: vault semantics, command contracts, permissions, `AGENTS.md`, and skill files.

If native chat integrations are revisited later, they should be treated as a transport-oriented runtime layer on top of the same CLI tool surface used by external harnesses. They should not create a second mutation path or bypass the permission system.

The first native-chat deliverable should be a cross-platform transport contract, not a Telegram-specific architecture. The reusable core should model:

- external user principals such as `telegram:123456` and `matrix:@alice:example.com`
- external chat spaces such as DMs, rooms, groups, guilds, channels, and threads
- bindings from external principals to stable assistant-side identities and optional later Phase 17 authorization subjects
- capability-based transport features such as messages, reactions, replies, attachments, message edits, and button-style interactions
- hierarchical chat spaces so Discord-style guild/channel/thread trees inherit policy cleanly

Platform adapters may still vary substantially in complexity. Telegram is mostly stateless bot I/O; Matrix is not. Some adapters require long-lived runtime state such as sync tokens, room state, media caches, and E2EE key stores. That state must live in daemon/runtime storage rather than vault notes or `.vulcan/cache.db`, because it is authoritative platform state rather than rebuildable vault-derived data. The vault should only store durable user-meaningful artifacts such as prompts, skills, memory files, and identity bindings.

The current boundary is documented in [`docs/assistant/pi_integration.md`](./assistant/pi_integration.md) and the re-scoped Phase 9.12 roadmap entries. The preserved native-runtime steering that was cut from the active roadmap now lives in [`docs/assistant/native_runtime_deferred.md`](./assistant/native_runtime_deferred.md), and the optional embedded-host follow-on is tracked separately in Roadmap Phase 9.21. Native chat adapters should only be reconsidered after the permission layer and daemon/service infrastructure are mature enough to support them safely.

## 17f. Vault-native skill command tools

Vault-defined callable tools should extend the existing assistant/tooling architecture rather than
creating a second extension system. The right model is Agent Skills-compatible skill commands
projected into a shared typed tool registry containing both built-in Vulcan tools and vault-defined
callables, with one execution substrate and one permission model.

Key design decisions:

- Skill command tools are callable request/response assets declared by a skill, distinct from
  skill instructions and plugins (event-driven hooks).
- Discovery must be static: tool metadata, schemas, and pack membership come from a manifest file
  such as `SKILL.md`; Vulcan must not execute user code merely to describe a tool.
- JavaScript-backed tools should reuse the same QuickJS runtime, trust gate, and permission profiles
  already used by `vulcan run` and plugins.
- CLI `tool` commands, `describe --format ...`, MCP live exposure, prompts/resources, and the
  internal JS `tools.*` API should all read from the same registry so the exported schema and live
  callable surface cannot drift.
- Host process execution should be explicit via dedicated `execute` vs `shell` permissions, not
  implied by `sandbox = none`.

The concrete manifest and rollout spec for this is tracked in
[`docs/assistant/custom_tools.md`](./assistant/custom_tools.md) and Roadmap Phase 9.24.

## 18. Recommended phased delivery plan

Phases 1–6 below are the original v1 plan and are complete; they are kept as the rationale for the core layering. Current status lives in `docs/ROADMAP.md`. Dependency edges are noted explicitly so that parallelizable work is visible.

### Phase 1: Core indexing
- File discovery, document table, frontmatter parsing, headings, block refs, links, aliases, tags.
- SQLite cache with `user_version`-based migration, rebuild path, diagnostics, and `doctor` command.
- `.obsidian/app.json` and `.obsidian/types.json` parsing.
- **No dependencies.** This is the foundation.

### Phase 2: Safe graph operations
- Backlinks, unresolved-link reporting, alias-aware resolution, move-safe rewrites.
- **Depends on:** Phase 1 (requires document table, link table, and alias resolution).

### Phase 3: Search
- FTS5 indexing, snippets, hybrid retrieval scaffolding.
- **Depends on:** Phase 1 (requires chunks and document table).
- **Independent of:** Phase 2. Can be developed in parallel with Phase 2.

### Phase 4: Properties and Bases
- Canonical property storage, relational projections, typed filtering, read-only subset of Bases evaluation.
- **Depends on:** Phase 1 (requires document table and frontmatter parsing).
- **Independent of:** Phases 2 and 3. Can be developed in parallel with either.

### Phase 5: Vectors
- Chunking pipeline, pluggable embedding providers, `sqlite-vec` integration, nearest-neighbor search, duplicate detection, clustering.
- **Depends on:** Phase 1 (requires chunks table) and Phase 3 (hybrid retrieval combines FTS and vector results).
- **Independent of:** Phases 2 and 4.

### Phase 6: Hardening
- Cross-platform watcher behavior, parser fuzzing, migration testing, performance tuning, CLI polish.
- **Depends on:** All prior phases. This is integration and stabilization work.

### Parallelism summary
After Phase 1 is complete, Phases 2, 3, and 4 can proceed in parallel. Phase 5 requires Phase 3. Phase 6 follows all others.

### Phases 7–19

Post-v1 phases are tracked in `docs/ROADMAP.md` and include:

- **Phase 7:** Post-v1 workflow features (move/rename variants, suggest, saved reports, link-mentions, automation)
- **Phase 8:** Performance optimizations
- **Phase 9:** CLI refinements, native workflows, and compatibility adapters — edit, browse TUI, auto-commit, additional commands, advanced search operators, enhanced templates (9.1–9.7), Dataview-compatible metadata and querying (9.8), Templater-compatible templates (9.9), shared task semantics with a Tasks adapter (9.10), native boards with Kanban compatibility (9.11), external-agent integration through JSON/MCP plus vault-native guidance and skills (9.12), native capture/automation with QuickAdd import (9.13), capability and adapter notes (9.14), the primary task model with TaskNotes compatibility (9.15), periodic notes with daily events (9.16), unified settings migration (9.17), **CLI redesign — two-level command hierarchy, note CRUD, query enhancements, JS runtime/REPL, web tools, git ops, integrated docs, task mutations (9.18)**, MCP/tooling hardening (9.19, 9.23), vault-native programmable skill command tools (9.24), and the completed pre-daemon boundary gate (9.29). Outline publishing (9.30) and folder-note normalization (9.31) are completed optional additions, not extensions of the Phase 10 prerequisite chain. Terminal editor integration through `vulcan lsp` and `vulcan.nvim` (9.40) is a planned optional addition that does not depend on the daemon.
- **Phase 10:** Multi-vault daemon with REST API — in progress. `vulcan daemon start/install`, the first vault-registry slice, sync supervision, and the companion transport exist; the REST API and full hosting consolidation (10.7) remain
- **Phase 11:** Git auto-versioning at the daemon level
- **Phase 12:** Device and file-tree synchronization through pluggable backends — the Git baseline (12.1–12.14) is implemented, with cryptographic identity, key management, synced secrets, deterministic artifact mergers, and selective materialization (12.15–12.20) as follow-ons; optional full-Space SilverBullet protocol support belongs here, while selective wiki exchange does not
- **Phase 13:** WebUI — the web app (`docs/specs/web-app.md`): one embedded single-page app that is the vault's wiki and its agent hub, updating live; milestone 1 covers reading and the hub, later milestones admin
- **Phase 14:** WebUI — note editor with Yjs co-editing sessions (decided 2026-12-17, replacing Automerge), advanced table editing (Advanced Tables-style)
- **Phase 15:** External knowledge hub and integrations — portable external-document bindings, deterministic pull/push routes, durable reconciliation state, connector capabilities, scheduling, and the first Outline/HedgeDoc/Git-wiki/SilverBullet connector wave
- **Phase 16:** Wiki mode with live collaborative editing
- **Phase 17:** Identity and delegable capability authorization — canonical authorization wiki objects, reserved control-plane mutations, rooted grants, monotonic attenuation, limited agent/automation/service/share credentials, permission-filtered queries, document-level secrets, and optional later OIDC binding
- **Phase 18:** Canvas support (parsing, indexing, CLI, WebUI rendering, interactive editor) and Excalidraw support (18.8)
- **Phase 19:** Vulcan Apps — immutable `.vapp` packages, sandboxed browser/QuickJS/WASM/CLI surfaces, capability-bound instances, logical storage profiles, vault-native and canonical data, and an experimental replicated structured-store boundary

Detailed mdbase and native vault-capability plans with Obsidian compatibility adapters remain **candidate capability tracks**, not numbered delivery gates. The SilverBullet appendix is promoted connector design referenced by Phases 12 and 15. Candidate durable Markdown/core slices may still be promoted independently; daemon, sync, browser editor, and runtime slices belong to Phases 10, 12, 14, and 15 respectively; editor-neutral language-server adapters are the 9.40 exception.

The design decisions in this document (three-layer architecture, cache as derived index, vault as source of truth, provider abstraction, parser pipeline) are load-bearing for all later phases. See the roadmap for dependency edges and implementation details.

## 19. Test strategy

Correctness is a core design goal, so the test strategy must be comprehensive and built alongside the implementation, not bolted on afterward.

### Unit tests

Every module should carry unit tests for its core logic:

- **Parser tests**: Frontmatter extraction, heading detection, block ref extraction, link parsing (wikilinks, Markdown links, embeds, aliased links, links with heading/block subpaths), callout recognition, and property type coercion. Test with well-formed input, malformed input, edge cases (empty frontmatter, unclosed wikilinks, nested blockquotes), and Unicode content.
- **Link resolution tests**: Shortest-path matching, absolute-path matching, ambiguous targets, alias-based resolution, resolution failures. These should test the resolver in isolation against a mock document index.
- **Chunking tests**: Verify that the same input always produces the same chunks (determinism). Test heading-boundary splitting, oversized blocks, empty documents, documents with only frontmatter, and configurable chunk size.
- **Property normalization tests**: Type inference, null/missing/empty distinctions, multivalue handling, link-valued property detection.

### Integration tests with test vaults

Maintain a set of test vaults in the repository (e.g., `tests/fixtures/vaults/`) that exercise specific scenarios:

- **`basic/`**: A small vault with a handful of interlinked notes, aliases, tags, and properties. Used as the baseline for graph correctness.
- **`ambiguous-links/`**: Notes with duplicate names in different folders, testing shortest-path resolution and ambiguity diagnostics.
- **`path-links/`**: Notes sharing the names `Notes` and `Leaf` across folders, linked by bare, path-qualified, partial-path, case-variant, relative, and Markdown links; `vulcan-app/tests/link_resolution_parity.rs` holds every resolving surface to the same answer for each.
- **`mixed-properties/`**: Notes with inconsistent property types for the same key (e.g., `status` as both a string and a list), testing lenient property handling.
- **`broken-frontmatter/`**: Notes with malformed YAML, unclosed delimiters, and mixed indentation, testing parser resilience and diagnostic output.
- **`move-rewrite/`**: A vault structured to test move-safe rewrites — after running a `move` operation, assert that all inbound links are rewritten correctly and no links are broken.
- **`bases/`**: A vault with `.base` files exercising supported filter and formula constructs, plus unsupported constructs that should produce diagnostics.
- **`dataview/`**: A vault exercising full Dataview compatibility: inline fields (all three variants), plain list items and task items (including nested items, Tasks plugin emoji shorthand), `file.*` metadata access, DQL queries (TABLE, LIST, TASK, CALENDAR with GROUP BY, FLATTEN, LIMIT, WITHOUT ID), inline expressions with `this` binding, the complete function library, link indexing (`[[Note]].field`), date/duration arithmetic, and DataviewJS blocks (detected but not evaluated). Tests inline field extraction, list/task parsing, `file.*` resolution, DQL compilation, expression evaluation, and type coercion.
- **`templater/`**: Templates using `<% %>` syntax with `tp.date`, `tp.file`, `tp.frontmatter`, `tp.system`, `tp.config` calls. Tests template parsing, variable expansion, whitespace control (`<%_`/`_%>`), and error diagnostics for unavailable features (e.g., `tp.web` without JS runtime). See Roadmap Phase 9.9.
- **`tasks-plugin/`**: Notes with `` ```tasks `` query blocks, tasks using emoji shorthand (📅 due, ⏳ scheduled, 🔁 recurrence, 🆔 identifiers, ⛔ dependencies), custom status characters (`[/]`, `[-]`, `[!]`), and recurring tasks with RRULE patterns. Tests Tasks DSL parsing, filter evaluation, dependency resolution, and recurrence expansion. See Roadmap Phase 9.10.
- **`kanban/`**: Kanban board files with `kanban-plugin` frontmatter, heading-based columns, card items with inline dates and tags, YAML config blocks, and an archive section. Tests board detection, column/card extraction, configurable date triggers, and linked page metadata. See Roadmap Phase 9.11.
- **`tasknotes/`**: TaskNotes task files with rich YAML frontmatter (status, priority, due, scheduled, contexts, projects, recurrence, blockedBy, timeEntries, reminders), custom user fields, and `.base` view files with filter/sort/group/formula configs. Tests task file parsing, field mapping, NLP input parsing, dependency graph construction, and Bases view evaluation with custom source types. See Roadmap Phase 9.15.
- **`periodic/`**: Daily, weekly, and monthly note folders with date-formatted filenames, testing periodic note discovery, reverse date resolution, `file.day` integration, and gap detection. See Roadmap Phase 9.16.
- **`agent-assets/`**: Sample `AGENTS.md`, prompt files, and harness-style skill bundles for external runtime integration. If Vulcan later adds session export/import, extend this fixture with transcript examples. See Roadmap Phase 9.12.
- **`daily-events/`**: Daily notes with structured event syntax under `## Schedule` headings (`- 09:00-10:00 Meeting @location(Zoom) #work`, `- all-day Holiday`). Tests event parsing, time range extraction, metadata (@key(value)) and tag parsing, lenient handling of non-event list items, and `events` cache table population. See Roadmap Phase 9.16.3.
- **`note-crud/`**: Notes for testing single-note CRUD operations: `note get` with heading/block-ref/lines/match selectors, `note set` with frontmatter preservation, `note create` with templates, `note append` under headings, `note patch` with single-match safety and regex patterns, and `--check` post-write diagnostics. See Roadmap 9.18.2.
- **`js-runtime/`**: JS scripts testing the vault API: `vault.note()` properties, `vault.graph` traversal, `vault.notes().where().sortBy()` collection operations, `vault.transaction()` atomicity, sandbox enforcement (memory/CPU limits, tier access restrictions), and `help()` introspection. See Roadmap 9.18.5.

Integration tests should run the full indexing pipeline against these vaults and assert on the resulting database state: row counts, resolved link targets, diagnostic entries, property types, event records, etc.

### Roundtrip and idempotency tests

- **Reindex idempotency**: Index a vault, then re-index it without changes. Assert that the database state is identical (no spurious updates, no changed content hashes).
- **Move roundtrip**: Move a file, then move it back. Assert that all links are restored to their original text.
- **Rebuild equivalence**: Build the cache from scratch, then build it incrementally from a partially-stale state. Assert that the final states are equivalent.

### Regression tests

When a bug is found, add a minimal test vault or test case that reproduces it before fixing. This prevents regressions and documents edge cases that the design did not anticipate.

### CLI output tests

For commands that support `--output json`, add snapshot or assertion-based tests that verify the JSON structure is stable. This is particularly important for agent consumers who depend on the output contract.

### Fuzz testing (Phase 6)

During hardening, apply fuzz testing to the Markdown parser and frontmatter extractor. The goal is to ensure that no input causes a panic, infinite loop, or memory safety violation. Use `cargo-fuzz` or `arbitrary`-based property testing.

## 20. Hard requirements for the implementation agent

The implementation agent should treat the following as mandatory:

- The vault remains the source of truth.
- The cache must be fully rebuildable.
- Raw and resolved link representations must both be stored.
- Properties must preserve raw fidelity and typed queryability.
- Vector search must remain backend-abstracted.
- The system must provide a clear repair and diagnostics path.
- The CLI must provide deterministic machine-readable input/output paths in addition to human-friendly ergonomics.
- Unsupported syntax must surface as diagnostics rather than being silently ignored.
- Correctness and repairability take priority over cleverness.

## Implementation checklist

- **Stable internal ids independent of paths** — **P0** — Required for rename safety and incremental repair.
- **Lossless raw frontmatter preservation** — **P0** — Needed for safe rewrites and diagnostic fidelity.
- **Raw + resolved link storage** — **P0** — Do not choose one or the other.
- **Periodic reconciliation scan** — **P0** — Watcher-only designs are brittle.
- **Stable `--output json` support across commands** — **P1** — Required for agent-safe automation and scripting.
- **Runtime schema/describe command** — **P1** — Lets agents inspect command contracts without external docs.
- **Dry-run for mutating operations** — **P1** — Preview before move, rewrite, delete, repair, or migration actions.
- **Input hardening for path/id/control-character failures** — **P1** — Assume hallucinated or adversarial arguments.
- **Field selection and streamed pagination** — **P1** — Protects context windows and improves composability.
- **Property catalog with observed types** — **P1** — Useful for query planning and diagnostics.
- **Chunk-level embeddings** — **P1** — Whole-note vectors are too coarse for many use cases.
- **Backend abstraction for vector store** — **P1** — Necessary because `sqlite-vec` is still pre-v1.
- **Doctor/verify command** — **P1** — Operational quality feature, not optional tooling.
- **Two-level command hierarchy** — **P1** — Clean grouping (`note`, `refactor`, `daily`, `web`, `run`, `git`, `help`) for both human discoverability and agent tool mapping.
- **Single-note CRUD (`note get/set/create/append/patch`)** — **P1** — Required for AI integrations to read/write individual notes without shell access.
- **`note patch` single-match safety** — **P1** — Fail on multiple matches by default to prevent unintended bulk edits from agent tool calls.
- **JS runtime sandbox enforcement** — **P1** — Tiered sandbox (strict/fs/net/none) with resource limits must be correct and tested.
- **CLI-to-tool parity** — **P1** — Every agent-facing tool that performs a vault operation maps to a CLI command with the same behavior and output format. MCP-only compound navigation tools such as `daily`, whose operations each map to a CLI subcommand) are the documented exceptions.

## References

[1] Obsidian Help: CLI — official note that the Obsidian app must be running.  
[2] Obsidian Help: Headless / Headless Sync — official standalone and sync-focused headless documentation.  
[3] Obsidian Help: Introduction to Bases.  
[4] Obsidian Help: Bases syntax — `.base` files, YAML syntax, views, filters, formulas.  
[5] Obsidian Help: Aliases.  
[6] Obsidian Help: Properties — default properties such as `tags`, `cssclasses`, `aliases`.  
[7] SQLite Documentation: FTS5 external-content tables.  
[8] sqlite-vec documentation and repository — `vec0` tables, vector types, metadata columns, pre-v1 status.  
[9] SQLite Documentation: JSON functions and JSONB.  
[10] SQLite Documentation: generated columns.  
[11] SQLite Documentation / forum guidance relevant to many-to-one indexing with JSON arrays and table-valued functions.
[12] Justin Poehnelt: You Need to Rewrite Your CLI for AI Agents — https://justin.poehnelt.com/posts/rewrite-your-cli-for-ai-agents/
[13] pulldown-cmark documentation — `Options::ENABLE_WIKILINKS`, `Options::ENABLE_GFM`, and `Parser::into_offset_iter`.
[14] Obsidian Help: Callouts and Internal links.
[15] comrak documentation — extensions for source positions, front matter, alerts, and wikilinks.
[16] tree-sitter-markdown README — correctness limitations and editor-oriented positioning.
[17] Dataview documentation — inline fields, DQL query language, inline expressions, DataviewJS, implicit metadata.
[18] Vulcan App Platform Specification v1 — `docs/specs/vulcan-app/v1/SPEC.md`.
[19] Vulcan App v1 Reference Application Contracts — `docs/specs/vulcan-app/v1/EXAMPLE_APPS.md`.
[20] Wasmtime releases and component-model documentation — https://github.com/bytecodealliance/wasmtime/releases and https://docs.wasmtime.dev/.

This document is intentionally opinionated. It is optimized to keep the first implementation correct, rebuildable, and extensible rather than feature-maximal.
