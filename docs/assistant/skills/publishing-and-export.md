---
name: publishing-and-export
description: Build static sites, export or package vault content, and operate Outline collection setup, publication, pull, exact document bindings, or named subtree routes. Use when the user asks about site builds, export profiles, EPUB/ZIP/SQLite/JSON/CSV output, Outline ZIP, collection or wiki discovery/creation, API publishing or pull, wiki synchronization, local/remote document identity, graph-based publication scope, publishing a subset of a mixed-audience vault (players vs GM, explicit content), publication gates and redacted links, reconciliation conflicts, render diagnostics, publish filters, content transforms, or route/link policy.
version: 7
tools:
  - site
  - export
  - publish
  - render
  - query
  - graph
  - config_get
  - help
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Publishing and Export

## When to Use This Skill

Use this skill when the user wants vault content rendered, packaged, published, or diagnosed for a
static output target or a configured Outline publication, import, or named route.

## Recommended Flow

- When a vault mixes audiences (private, GM-only, player-readable, explicit), publish through a profile bound with `permissions = "<audience profile>"` instead of relying on the query alone. The bound profile governs selection, links, embeds, evaluated queries, backlinks, and attachments; notes it hides are listed as `hidden_by_permissions` and never published. Links to notes it cannot read are redacted (no title, no path; empty placeholder by default, alias dropped unless `excluded_target_keep_alias = true`), embeds of them are dropped, and `excluded_target_policy` defaults to `redact`. Always start with `--dry-run` and confirm the report's `permissions.profile` before a live run.
- The publication gate (the bound profile's `publication` rules plus the `on_pre_publish` hook) reads the notes on disk and refuses the whole run on any violation, listing each note and reason; a dry run reports the same list. Fix the notes, then publish again. Use `publish outline <profile> --skip-violations` only when the user wants the rest published now; skipped notes keep their existing remote documents and are reported under `gate.skipped`. A redacted link can leave an awkward sentence: review `redacted` diagnostics in the dry run (or set `links_within_selection = true`) and rewrite the sentence rather than publishing the gap. Run `vulcan doctor` to see audience issues before publishing.
- Use `vulcan render` for one Markdown file or stdin. Files inside the vault render with Dataview, Tasks, and `.base` embeds evaluated under the selected `--permissions` profile; `--raw` renders the source as-is. `dataviewjs` blocks run in the strict sandbox, or fully in a vault trusted with `vulcan trust`; `--dataviewjs off|static|on` overrides that for one command. Evaluated exports follow the same policy, so their output includes `dataviewjs` results unless a profile or `--dataviewjs off` turns them off.
- Markdown, JSON, ZIP, and SQLite exports carry note source unless `--evaluate` (or a profile's `evaluate = true`) is set; then queries and embeds are written as their results, scoped to the selected profile. Use it when the recipient will not run Dataview; keep source when the export is a backup or will be re-imported.
- Use `vulcan export ...` for one-off artifacts such as Markdown, JSON, CSV, graph, EPUB, ZIP, SQLite, search index, or frontend bundle outputs.
- Use export profiles for repeatable export settings.
- Use `vulcan site build --profile <name>` for static sites and `vulcan site doctor` for publish diagnostics.
- Omitting a query exports the full vault. Use a query for one selection rule or `--selection-json` for an additive plan that unions query clauses and bounded or recursive graph traversals. Review global exclusions and permission boundaries because they also stop graph traversal.
- EPUB exports render Dataview blocks, DataviewJS blocks, and embedded `.base` views with the selected `--permissions` profile. A view from an unreadable `.base` file renders as a `Bases error:` panel, and lists cover only readable notes. Do not rerun with a broader profile just to fill those panels.
- When the selected notes live below a folder that should not appear in Outline (for example `Worlds/Chronicles/`), set the profile's `local_roots` so that folder maps to the collection root; otherwise every ancestor folder becomes a wrapper document and existing top-level documents would be moved under it. Check the dry run's `update_and_move` count before a first push to an existing collection.
- Use `vulcan export outline-zip ... --dry-run` to inspect the complete Outline-compatible hierarchy and diagnostics before writing an archive.
- Use `vulcan outline collections list <profile>` to discover accessible wiki names and immutable UUIDs. `create` binds the returned UUID to that profile by default; use `--no-bind-profile` only when the collection is intentionally unmanaged, and use `bind` to adopt an existing UUID. Preview create, update, bind, archive, and restore with `--dry-run`.
- When a publication profile has no `collection_id`, set `auto_create_collection = true` or use `publish outline <profile> --create-collection` for the first live publication. The configured `collection_title` becomes the collection name and the returned UUID is stored in shared config before document reconciliation. Publish dry-run cannot inspect a collection that does not exist; preview provisioning with `outline collections create <profile> <title> --dry-run`.
- Prefer a named `[integrations.routes.<name>]` route for an Outline wiki that will be pulled or pushed repeatedly. Start with `vulcan integration validate <name>` and `vulcan integration plan <name>`, then use `integration run <name>`. Validation parses the referenced outgoing query, query JSON, or additive selection plan so malformed selectors fail before remote planning. The route owns local/remote subtree topology, direction, authority, archival policy, exact ID/path overrides, work limits, and interval; the referenced publication profile still owns API connection, outgoing selection, and rendering transforms.
- Use `authority = "review"` for collaborative wikis unless the user has explicitly declared one side authoritative. `review` stops on unresolved drift and supports `integration run <name> --interactive`. `local` publishes managed local state first; `remote` materializes remote state first. Every mirror phase uses the canonical vault as its boundary.
- Use `vulcan integration bind <route> <remote-id> <local-path> --dry-run` before adopting an already existing local note as an already existing Outline document, then apply only after verifying both identities. Binding rewrites neither document. Use `bindings` to inspect and `unbind` to remove only identity state. Do not hand-edit the mapping file.
- On Android, route checkpoints and Outline pull/publication mappings use per-vault Termux-private state. An older shared-storage state file is copied on the first live operation while the private lock is held; do not delete the old state or downgrade to a build that writes it again during migration.
- Use `vulcan integration status <name>` after failures or interruptions. Live route runs are locked and checkpointed. `integration run --scheduled` is the non-daemon timer entrypoint and runs only enabled routes whose configured interval is due; `--all` ignores schedules. A route with `owner_device` only applies on that device (live `--all` and `--scheduled` runs skip it elsewhere); on any other device, plan or dry-run instead of changing `owner_device` to get past the refusal.
- Prefer `vulcan export outline-zip --profile <name> --path <archive.zip>` when the archive must match API publication. It reuses the profile's selection, collection title, content/link transforms, link fallback policies, and TOC setting without requiring API endpoint, collection ID, or token fields; do not combine profile mode with direct rendering flags. Compare ZIP document hashes with API report `projections` when verifying parity.
- For API publication, inspect the configured profile and run `vulcan publish outline <profile> --dry-run` first. A dry run performs remote reads but does not mutate Outline or create mapping state.
- Review each structured remote-drift conflict's kind, changed dimensions, and base/local/remote metadata before a live publication. Prefer repeating `--overwrite-conflict <source-path>` for only the reviewed managed documents. Use `--overwrite-conflicts` only when every reported conflict should be replaced; check `overwritten_conflicts` in JSON output.
- When a person is present at a terminal, `--interactive` can review and approve each push conflict. Cancellation remains mutation-free, and Vulcan re-plans after approval before applying.
- For inbound Outline content, always start with `vulcan pull outline <profile> --into <vault-directory> --dry-run`. Keep the destination stable across runs. Default conflicts preserve local files; choose `--interactive`, `--conflict-markers`, or `--overwrite-conflicts` only after reviewing the plan. Conflict-marker mode uses Git diff3, reports clean non-overlapping merges as `auto_merged`, and writes localized markers only for overlapping hunks.
- Check each conflict's `conflict_markers_available` value. Missing managed notes and attachment conflicts cannot use text markers; retain/cancel them or explicitly overwrite from Outline. A missing managed note is never silently reported unchanged.
- Manage written diff3 markers with `--conflict-operation status|continue|abort`. Status and abort are local and need no token; preview abort with `--dry-run`. Continue fails while any complete or malformed managed marker remains, and abort restores only the LOCAL side after preflighting every file and permission.
- Scope large inbound collections with repeatable `--root-document <remote-id>`, optional `--max-depth <n>`, and repeatable `--exclude-document <remote-id>`. Use IDs from Outline, not titles. Confirm that intentionally unselected managed documents appear as `out_of_scope`; missing-document policies never apply to them.
- Keep `--max-documents` at a deliberate bound (10,000 by default). A changing, duplicate, or incomplete paginated listing fails closed; retry it rather than increasing the bound. Pull state is tied to the normalized connector server and records exact remote source plus available revision metadata, so do not copy a profile state file between servers.
- Review `remote_capabilities` in pull JSON: Vulcan validates the Markdown response contract, collection membership, acyclic hierarchy, and consistent revision/timestamp coverage. A live apply re-lists the collection and fails before mutation unless the ID-sorted snapshot is identical; Outline has no documented stable server-semver probe, so conformance is behavioral.
- Keep `--max-content-bytes`, `--max-attachments`, `--max-attachment-bytes`, and `--max-total-attachment-bytes` proportional to the reviewed collection. Raise a limit only after checking the dry-run scope; API response bodies retain an independent hard cap.
- Portable sibling collisions, including Unicode-collision cases, are deterministically disambiguated with remote-ID-derived suffixes. Treat remaining path-length or missing-parent errors as remote hierarchy issues to resolve in Outline; do not hand-edit durable mappings. Reference-style and complex Markdown attachment/document destinations remain supported and code spans are ignored. Review `diagnostics` for preserved HTML, unsupported directives, or attachment destinations that could not be rewritten safely.
- To publish pulled notes back to the same Outline objects, first review `vulcan publish outline <profile> --adopt-pulled --dry-run`, then apply with `--adopt-pulled`. Adoption is explicit, includes only paths selected by the publication profile, reuses pulled attachment URLs, and fails if the remote binding drifted or is already owned. Confirm the report's `adopted_pull_bindings` count before applying. If the pulled notes were moved since the pull, pass `--adopt-map <file>` (remote ID to current path, JSON or `<id> <path>` lines), and `--adopt-pulled-from <pull-profile>` when another profile did the pull; never hand-edit pull or publish state to make paths match.
- Remote title and hierarchy changes preserve existing local paths by default. Use `--apply-remote-moves` only after reviewing the dry-run source, destination, and rewritten backlink paths; the move workflow preserves local-only note edits and updates resolvable local links.
- Missing remote documents are retained by default. Prefer `--archive-missing <vault-directory>` for recoverable removal. Permanent `--delete-missing` requires `--confirm-delete-count <exact-live-count>`; obtain the count from a dry run. Interactive mode can retain, archive to `<destination>/_removed`, or delete each missing document.
- A live pull reports phase/item progress in human mode and journals its `operation_id` before mutation. If it is interrupted or cancelled, rerun the same command and confirm `resumed_operation`; Vulcan re-plans under the shared vault write lock and clears the journal only after the incremental scan succeeds.
- Attachments removed from remote Markdown remain managed and retained by default and are counted as `stale_attachments`. Prefer `--archive-stale-attachments <vault-directory>` for cleanup. Permanent `--delete-stale-attachments` requires the fresh dry-run count through `--confirm-stale-attachment-delete-count`; never infer this count from an older run.
- After upgrading an older mapping, normalization-only conflicts may require a one-time reviewed overwrite to seed Outline's observed representation. Do not delete or hand-edit state, and do not assume every content-only conflict is normalization rather than a real remote edit.
- After a successful or interrupted live publication, rerun the same profile rather than editing reconciliation state. Durable mappings allow Vulcan to adopt completed work and continue safely.
- Inspect link policy, route collisions, asset policy, publish filters, and hidden-content transforms before changing output.

## Guardrails

- Exports and sites should be reproducible from vault source plus config.
- Outline publication is one-way: the local vault remains canonical. Do not treat remote edits as input. Remote drift fails closed unless the user explicitly authorizes the named source with `--overwrite-conflict` or authorizes all reported conflicts with `--overwrite-conflicts` after a dry run. Neither control affects unmanaged documents, and unresolved conflicts prevent all mutations.
- A named Outline route is the explicit exception to using focused one-way commands independently: it composes them according to declared authority while keeping the materialized vault as the handoff. It still never performs implicit last-writer-wins reconciliation.
- Route validation errors for overlapping local roots, remote scope, exact local paths, or shared push profiles are ownership failures. Change topology rather than bypassing validation. Keep recoverable archive policies for unattended runs; permanent deletion remains a focused command with an exact live-count confirmation.
- Outline mappings under `.vulcan/publish/outline/` on desktop and the corresponding per-vault private directory on Android are durable state, not rebuildable cache. Do not delete or hand-edit them as a routine repair step.
- Do not replace a profile collection UUID when durable publication state exists. Collection archive is recoverable but requires `--allow-bound` while any profile still references the UUID; Vulcan intentionally does not expose permanent collection deletion.
- Outline pull state under `.vulcan/integrations/outline-pull/` is also durable. Pull and publish state are deliberately separate and do not imply bidirectional synchronization. Missing remote documents remain local unless archive or exact-count-confirmed delete is selected. Referenced Outline attachments are downloaded to deterministic `_attachments/` paths; local attachment drift is preserved unless reviewed overwrite is authorized.
- The pull store references verified content-addressed remote/base snapshots under its `sources/` directory. Back up the entire `.vulcan/integrations/outline-pull/` tree together; copying only `<profile>.sqlite` omits required diff3 baselines. Mapping state is SQLite (`<profile>.sqlite`, with `-wal`/`-shm` companions while in use); a leftover `<profile>.json.migrated` is a backup from an automatic upgrade, never an input.
- Custom link transforms require an explicitly configured `custom` policy and a trusted vault-local script. Keep the transform deterministic and free of I/O.
- Generated folder placeholders exist only in the output or remote collection. Add a configured folder note when authored landing-page content is required.
- Do not silently publish private or hidden sections; check include/exclude filters and content transforms.
- Never pass a wider `--permissions` (it cannot widen a bound profile anyway), remove a publication's `permissions` binding, or loosen its gate rules to get a refused publication through. Keep one audience per note: move GM material into its own note instead of hiding it in a player note.
- Broken links should be handled by configured link policy, not by ad hoc deletion.
- For site work, prefer profile edits over command lines that cannot be repeated.

## Example Moves

- Build a public static site profile and diagnose unpublished links.
- Export a selected set of notes to EPUB while excluding private callouts.
- Build a selection plan from several graph seeds, preview its provenance, and reuse it in an export or publication profile.
- Dry-run an Outline publication, inspect structured drift evidence, selectively authorize reviewed source paths, then apply the same profile while monitoring stderr progress.
- Dry-run an Outline pull into an explicit namespace, then preserve, overwrite, or materialize markers for reviewed local/remote conflicts.
- Configure and validate a collaborative-player-wiki mirror route, explicitly bind pre-existing documents, plan it, then run it interactively and inspect durable status.
- List an Outline workspace's collections, create and bind a missing player wiki, then publish the configured selection into it.
- Render one note to HTML to inspect markdown/parser behavior.
