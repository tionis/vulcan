# CLI Guide

This guide documents the current user-facing Vulcan CLI. It matches the implemented command surface in this repository. For architecture and design decisions, see `docs/design_document.md`.

## Build and first scan

Vulcan's minimum supported Rust version is 1.88. The repository pins Rust 1.88 through `rust-toolchain.toml`, so a `rustup`-managed toolchain is selected automatically. Build the release binary from the repo root:

```bash
cargo build --release -p vulcan-cli --bin vulcan
```

The binary is written to:

```text
./target/release/vulcan
```

Typical first run against a vault:

```bash
./target/release/vulcan --root ~/wikis/mimir index init
./target/release/vulcan --root ~/wikis/mimir index scan
./target/release/vulcan --root ~/wikis/mimir --limit 5 query --where 'status = open'
./target/release/vulcan --root ~/wikis/mimir browse
```

For committed-history device synchronization, including a detached Git directory for Android shared storage, see [Git-backed device synchronization](guide/git-sync.md). Git-over-SSH authentication (the device key, enrollment on `vault clone`/`add`, `device replace`, `devices revoke`) is covered in [Device keys](guide/device-keys.md) and `vulcan help device-keys`. `vulcan sync run` is a finite direct workflow and does not require the daemon. `vulcan sync refresh` asks the daemon to bring a wiki up to date before work starts and reports a paused branch; agent session hooks run it (see `vulcan agent print-config`).

### Declarative device setup

`daemon.toml` declares the device: vaults (with an optional `source` to clone from), device-local
permission profiles and per-vault settings, named remotes, workers, agents, notifications and bots.

- `vulcan daemon plan [--file <path>] [--prune] [--no-service]`: compare the file with the device; exits 0 when nothing would change, 2 when changes are pending, 1 on an error.
- `vulcan daemon apply [--dry-run] [--file <path>] [--prune] [--no-service] [--accept-remote <id>]`: store identities, clone missing vaults from `source`, install the daemon service when missing, and restart a daemon that runs an older configuration or executable. `--accept-remote` accepts the IndieAuth identity that a vault's `[mcp_remote]` now asks for on this device. `--prune` also removes undeclared state (identities, scan state, API tokens, remote OAuth state), but keeps the remote of a vault that still opts in to serve it; vault files are never deleted. On Linux, apply refuses to restart when systemd runs a `vulcan-daemon.service` from another configuration directory; use `--no-service` for a configuration under another `XDG_CONFIG_HOME`.
- A top-level `managed_by = "<tool>"` makes CLI edits of the file refuse and print the TOML to add to that tool's source; the global `--force-local-edit` edits anyway.

See [Declarative device configuration](guide/device-config.md) or `vulcan help device-config`.

### Daemon branch replay

A designated daemon can replay a branch whose `guarded-rebase` (or `rebase`) pull stopped on a
conflict: the resolution agent resolves each conflicted commit in a scratch worktree, and the
branch moves only if every commit replays cleanly. The daemon has an explicit wiki allowlist. The
principal commands are:

```sh
vulcan daemon config set-agent resolution --base-url <url> --model <model> --api-key-env <name>
vulcan daemon config set-conflict-worker --wiki <id> --dry-run
vulcan daemon config set-conflict-worker --wiki <id>
vulcan daemon conflict-status
vulcan --output json daemon conflict-status
vulcan daemon config clear-conflict-worker
```

The configuration is loaded at daemon startup, so restart the daemon after changing the worker.
Provider secrets are read from the named environment variable, never stored in daemon config. The
worker skips paused or actively syncing wikis, and status reports `replayed_branch` or
`declined_replay` per wiki. See the
[complete setup and status schema](guide/git-sync.md#unattended-branch-replay).

`vulcan daemon stop` is a syncing shutdown, not an immediate kill. It queues a final retained sync
for each active Git-backed registration, waits up to 30 seconds, and then cooperatively cancels
unfinished final jobs before completing shutdown. Ctrl-C and supported service-manager termination
use the same path. After suspend, a detected clock gap queues an immediate resume sync. These paths
retain normal pause, permission, lease, and recovery behavior and cannot promise remote
publication after abrupt power loss, a forced kill, or unavailable networking.

For a manually installed portable binary, `vulcan self-update check` inspects the binary's update
channel and `vulcan self-update apply --dry-run` downloads and verifies an update without replacing
the executable. Portable installations can also project a trusted unattended update into the native
user scheduler with `vulcan self-update schedule install --dry-run`; package-managed installations
must update through their package manager. See the
[portable update guide](installation.md#update-channels-and-portable-self-update), including its
[unattended setup](installation.md#unattended-portable-updates), and the
[update-channel specification](specs/update-channels.md) for channel selection, platform timing,
daemon coordination, current signing status, and trust/downgrade controls.

## Self-discovery

The CLI is designed to be self-describing at runtime.

- `vulcan --help` shows the top-level command groups.
- `vulcan <command> --help` shows command-specific syntax, caveats, and examples.
- `vulcan help` shows the integrated topic index, and `vulcan help <topic>` expands one command or concept.
- Topics include command docs (`help note get`), concepts (`help filters`, `help sandbox`), and JS/runtime reference entries (`help js`, `help js.vault`, `help js.plugins`).
- `vulcan describe` prints a compact command inventory for humans.
- `vulcan --output json describe` prints the runtime command schema in machine-oriented JSON.
- `vulcan --output json describe --format openai-tools` exports OpenAI function-calling tool definitions.
- `vulcan --output json describe --format mcp` exports MCP-style tool definitions.
- MCP lists every tool the permission profile (`--permissions`) allows and nothing else; there is no separate tool selection. Choose a narrower profile to expose fewer tools.
- MCP HTTP checks a browser `Origin` as a complete `http(s)://host[:port]` value: loopback listeners accept `localhost`, `127.0.0.1`, and `[::1]`; non-loopback listeners require their exact bind IP. Origins with paths, credentials, queries, or fragments are rejected. This is a browser request check, not a substitute for a token or OAuth grant.
- MCP HTTP accepts a single unambiguous `Content-Length` for request bodies; duplicate framing or authorization headers, malformed header lines, and chunked request transfer encoding are rejected before dispatch. Configure a reverse proxy to forward a normal length-delimited request body.
- MCP query pages default to 50 compact rows, daily list/range pages default to 20 rows, and a long note returns its beginning with a link to its `vulcan://note/{path}` resource.
- A named remote write that outlives its response deadline returns an indeterminate tool error with `operation_id` and `status_path`. Query `GET <public-origin><status_path>` with a current bearer token for the same connection grant; the response reports whether dispatch occurred, the retained state, and any known commit outcome. Known terminal status is retained for 30 days and unknown terminal status for 90 days; after expiry, inspect the vault. The timed-out MCP session is retired. Never replay an unknown write merely because its HTTP response timed out; proxy the `/operations/<id>` subpath alongside the MCP resource path.
- `vulcan help mcp-remotes` documents named remote initialization, concurrent instances, multi-vault hosting, per-connection consent, credential migration, and recovery. Definitions are device-global; vault profiles remain in shared/local vault configuration. Local stdio and loopback HTTP still work without a daemon or named remote.
- `vulcan help chatgpt-mcp` documents the private ChatGPT Developer Mode setup with named IndieAuth remotes, the `daily-wiki-agent` profile, and daily/task packs; advanced external OIDC remains available.
- `vulcan completions <shell>` generates shell completions.

Useful starting points:

- `vulcan note --help`
- `vulcan search --help`
- `vulcan help filters`
- `vulcan help query`
- `vulcan periodic --help`
- `vulcan vectors --help`
- `vulcan saved --help`
- `vulcan plugin --help`
- `vulcan edit --help`
- `vulcan browse --help`
- `vulcan skill --help`
- `vulcan help skill`
- `vulcan help skill-command`

## Global options and output behavior

These global flags are available on all commands:

- `--vault <NAME>` (or `VULCAN_VAULT`): a vault registered on this device, by its ID (`vulcan vault list`); works from any directory
- `--root <DIR>` (or `VULCAN_ROOT`): the vault root directory, used as named (a `.vulcan.toml` pointer in it still resolves); `--root` and `--vault` are mutually exclusive, and setting both variables is an error
- `-C, --directory <DIR>`: run as if Vulcan was started in `DIR`, like `git -C`. Relative paths resolve from `DIR`, and without `--root` or `--vault` the vault is discovered from `DIR`; an explicit `-C` ignores `VULCAN_ROOT` and `VULCAN_VAULT`. Repeated `-C` options apply in order
- Without any of these, the vault is discovered from the current directory (see the design document's vault discovery rules)
- `--output <human|markdown|json>`: output format
- `--refresh <off|blocking|background>`: override automatic cache refresh for cache-backed commands
- `--route <direct|daemon|auto>` (or `VULCAN_ROUTE`, else the device's `[client] route` from `vulcan device config set-route`, else `direct`): where routable reads run. `direct` (the default) reads the cache in this process. `daemon` asks the running daemon, which answers from its retained index after an index barrier confirms every change made before the request is indexed, and fails with `daemon_unavailable` when it cannot. `auto` asks the daemon when it hosts the vault (registered with `vulcan vault add` and indexed) and runs directly otherwise. Routed output is identical to direct output. Currently routable: `query` with a DSL, `--json`, or DQL query (not `--where` alone or `--list-fields`), keyword `search` (not `--mode hybrid`, which embeds the query with this process's provider), `ls`, `tasks query` (not while a TaskNotes status auto-archives, whose upkeep runs first and needs a fresh cache), `graph stats`, `graph hubs`, and `graph path` (with both notes named), which the daemon answers from a graph it keeps until the cache changes, `note info`, `note links`/`links`, and `note backlinks`/`backlinks` with a named note, and `numerals eval` and `metabind list` of a note inside the vault, which the daemon evaluates with JavaScript engines it already has loaded.
- `--fields <a,b,c>`: select columns on list-style output
- `--provider <NAME>`: override the embedding provider for vector commands
- `--limit <N>`: cap returned rows
- `--offset <N>`: paginate list output
- `-v`/`--verbose`: raise the diagnostic level; repeat for more (`-v` verbose, `-vv` debug, `-vvv` trace)
- `-q`/`--quiet`: suppress progress, warnings, and other non-essential stderr output (wins over `-v`)
- `--no-header`: suppress table headers for tabular human output
- `--color <auto|always|never>`: control ANSI color output

Verbosity levels:

- Levels are ordered `quiet < normal < verbose < debug < trace`; each level includes the output of the levels below it. Commands that only distinguish "extra detail" treat every level from `verbose` up the same way.
- `VULCAN_VERBOSITY=quiet|normal|verbose|debug|trace` sets the default level when neither `-v` nor `-q` is given; `VULCAN_QUIET=1` remains equivalent to `-q`.
- Global flags may appear before or after any subcommand. Repeat `-v` in one position (`-vv`, or `-v --verbose`); a count given at a deeper subcommand replaces one given earlier rather than adding to it.
- Vulcan processes launched by Vulcan itself (the detached `daemon start --detach` child and the daemon restart after `self-update run`) inherit the level and `--color`. They do not inherit `--output`, `--vault`, `--root`, `-C`, or scoping flags, because each child keeps its own output contract and scope. Installed service units are not rewritten with a level; set `VULCAN_VERBOSITY=<level>` in `daemon.env` in the Vulcan config directory instead, which `daemon start` reads on every platform when no `-v`/`-q` is given.

Output rules:

- `--output json` is the stable scripting and agent surface.
- Row-oriented commands emit line-delimited JSON.
- Single-report commands emit one JSON object.
- Command failures in JSON mode emit `{"error":"...","code":"..."}` on stdout with a non-zero exit code.
- Many query commands also support `--export <csv|jsonl> --export-path <FILE>`.
- In non-interactive mode, Vulcan does not open fuzzy pickers or TTY prompts.

## Configuration layering and automatic refresh

Vulcan uses two vault-local config files:

- `.vulcan/config.toml`: shared vault config that is intended to be synced with the vault
- `.vulcan/config.local.toml`: optional device-local override loaded after `config.toml`

Precedence is:

1. `.vulcan/config.local.toml`
2. `.vulcan/config.toml`
3. `.obsidian/app.json`
4. Built-in defaults

`vulcan index init` creates `.vulcan/config.toml`, `cache.db`, and a default `.vulcan/.gitignore` that tracks `config.toml`, saved report definitions, `.vulcan/templates/`, and shared publication bindings in `.vulcan/bindings/` while ignoring `config.local.toml`, the cache, and other device-local state. An existing `.vulcan/.gitignore` is never rewritten; add `!templates/` and `!templates/**` (or `!bindings/` and `!bindings/**`) to it by hand if your vault keeps templates or shared bindings there. It also detects importable Obsidian settings and reports them; use `vulcan index init --import` to apply every detected importer immediately. Use `vulcan index init --agent-files` to write the bundled `AGENTS.md` template, default Agent Skills-compatible `.agents/skills/<name>/SKILL.md` reference files, and prompt examples into the vault. Add `--example-tool` to also scaffold a starter skill command under `.agents/skills/<example>/scripts/` with the corresponding `metadata.vulcan.commands` entry in `SKILL.md`.

Automatic cache refresh is configured under `[scan]`:

```toml
[scan]
default_mode = "blocking"
browse_mode = "background"
```

Meaning:

- `default_mode` controls one-shot cache-backed commands such as `note backlinks`, `note links`, `note diff`, `query`, `search`, `graph`, and refactor commands that depend on current cache state.
- `browse_mode` controls `vulcan browse`.
- `off` uses the current cache as-is.
- `blocking` runs an incremental scan before the command continues.
- `background` is intended for long-lived interactive surfaces; one-shot commands treat it the same as `blocking`.

Use `--refresh` to override the configured behavior for one invocation:

```bash
vulcan --refresh off note backlinks Projects/Alpha
vulcan --refresh background browse
```

Note resolution rules:

- Commands that take a note reference accept a vault-relative path, filename, or alias.
- Some single-note commands allow omitting the note in a TTY and will open the built-in picker instead.
- When `--output json` is active, or when stdin/stdout is not interactive, Vulcan will not auto-prompt.

### Command aliases

Vulcan expands command aliases before clap parses the final argv. Aliases live under `[aliases]` in `.vulcan/config.toml` and are merged with a small built-in default set.

Example:

```toml
[aliases]
q = "query"
t = "tasks list"
today = "daily today"
ship = "query --where 'status = shipped'"
```

Behavior:

- Built-in defaults currently include `q`, `t`, and `today`.
- Vault-local aliases override built-in aliases when they use the same name.
- Use `vulcan config show aliases` to inspect the effective alias map.
- Alias expansion happens before clap parsing, so aliases can target grouped commands such as `tasks list` or `query --where ...`.

## Command catalogue

### Indexing, cache, and local service commands

- `vulcan index init [--import|--no-import] [--agent-files]`: create `.vulcan/`, `cache.db`, `config.toml`, and the local ignore rules; optionally import detected Obsidian settings and write the bundled `AGENTS.md` and skills.
- `vulcan agent install [--reset <skill>] [--overwrite] [--dry-run] [--target <dir>]`: install agent scaffolds and refresh bundled skills marked with `metadata.vulcan.managed: true`. Same-name unmarked skill packages are preserved wholesale. `--reset <skill>` deliberately replaces and enrolls one bundled skill; repeat it for several names. `--overwrite` is the broad compatibility escape hatch for all bundled skill names. `--dry-run` lists what would be created or updated without writing. `--target <dir>` installs into another directory, such as the repository root agents start in when the vault is a subdirectory (`vulcan --root wiki agent install --target .`). `AGENTS.md` is create-only. Vault prompt files for MCP `prompts/*` are yours to write in `assistant.prompts_folder`; nothing is installed there.
- `vulcan index scan [--full] [--no-commit]`: perform an incremental or full scan and refresh the cache.
- `vulcan index rebuild [--dry-run]`: rebuild the cache from disk.
- `vulcan index repair fts [--dry-run]`: rebuild the full-text search index from cached chunks.
- `vulcan index watch [--debounce-ms <MS>] [--no-commit]`: keep the cache fresh from filesystem events.
- `vulcan index serve [--bind <ADDR>] [--no-watch] [--debounce-ms <MS>] [--auth-token <TOKEN>]`: start the local HTTP API server backed by the cache. Its authenticated root document lists the legacy endpoint paths plus route-derived query/response schemas and explicit feature availability.
- `vulcan cache inspect`: show cache sizes and row counts. Documents are counted by kind: notes, bases, canvases, `.excalidraw` drawings, and attachments (every other file).
- `vulcan cache verify [--fail-on-errors]`: verify cache invariants.
- `vulcan doctor [--fix [--dry-run]] [--fail-on-issues] [--compat silverbullet] [--group-by folder|file|target] [--code <code>]... [--path <prefix>] [--target <target>]`: report broken or suspicious vault state; `--fix` applies only deterministic repairs. `--group-by` groups link issues the way Obsidian's Broken Links plugin does, by the folder or note holding them (`/` is the vault root) or by what they point at (case-insensitive), under `link_groups` in JSON, each issue with its `section`; the report's sections still list them. `--path` narrows every section to a note or folder, matched on whole path components. `--code` (repeatable: `unresolved-link`, `outside-vault-link`, `ambiguous-link`, `missing-heading`, `missing-block`, `malformed-subpath`, `missing-anchor`, `position-out-of-range`, `broken-embed`, `broken-canvas-ref`) and `--target` keep only matching link issues and leave the other sections out. The summary counts what the filters keep, so `--fail-on-issues` judges only that. Grouping is computed per run; nothing is stored in the cache. Links in `[silverbullet]` space folders are checked by SilverBullet's rules (exact headers, declared `$anchor`s, positions inside the page), and `silverbullet_links` lists, as information that never counts as an issue, the links SilverBullet and Obsidian resolve differently. `--compat silverbullet` prints a different report instead: what the space folders hold that SilverBullet and Vulcan read differently or that only SilverBullet acts on. It lists the links resolved differently, unsupported syntax (unclosed `${…}` directives and baked sections, data blocks named after a built-in tag), baked sections as generated regions with their expressions, `${…}` directives and the page variables they assign as runtime output, `space-lua` and `space-style` blocks outside `Library/` that SilverBullet does not load, the files under each space's `Library/`, and pages with `share.*` frontmatter. Nothing is evaluated; only unsupported syntax and inactive blocks count for `--fail-on-issues`. For a vault that is the `docs_dir` of an enclosing MkDocs project, or the project root holding it, the `mkdocs` section lists what breaks only on the built site: `mkdocs-nav-missing` (a `nav` entry naming no file in `docs_dir`), `mkdocs-nav-outside-docs` (a `nav` entry climbing out of `docs_dir`), `mkdocs-link-outside-docs` (a link from a page in `docs_dir` to a vault file outside it, which MkDocs does not publish), and `mkdocs-config-unreadable` (the configuration does not parse, so `nav` was not checked; Python and `!ENV` tags are fine). Nav entries carry the configuration's path relative to the vault (`../mkdocs.yml` from a `docs_dir` vault) and their line; URLs and absolute paths are left alone. Links above a `docs_dir` vault are `outside-vault-link` issues already. The link check needs the index; the `nav` check does not.
- `vulcan cache vacuum [--dry-run]`: run SQLite `VACUUM` on the cache.
- `vulcan checkpoint create <name> [--git]`: capture the current cache state under a checkpoint name, replacing an older one of that name. `--git` also tags the current commit as `checkpoint/<name>` (as `vulcan git snapshot --replace` does), so one command records the cache-level and the Git-level state; the tag is taken first, and nothing is recorded when it fails.
- `vulcan checkpoint list`: list saved scan and manual checkpoints.
- `vulcan export markdown|json|csv|epub|zip|outline-zip|silverbullet-space|sqlite [<query>] ...`: materialize notes as combined documents, datasets, books, spaces, or archives. Omitting `<query>`, `--query-json`, and `--selection-json` exports the full vault (`from notes`). `--selection-json` accepts the shared additive query/graph selection plan. `outline-zip` plans Outline's sibling file/directory hierarchy and accepts `--profile <name>` to reuse an Outline publication profile's selection and rendering settings without requiring its API fields; see [Outline publishing](guide/outline-publishing.md). `silverbullet-space` writes a SilverBullet space folder or `.zip` for `silverbullet publish`, with `--queries`, `--scripts`, and `--space-runtime` policies and `--dry-run`; see [the information hub guide](guide/information-hub.md#exporting-a-space-and-silverbullet-publish).
- `export markdown|json|zip|sqlite --evaluate [--dataviewjs off|static|on]` writes notes with Dataview, Tasks, `.base` embeds, and note embeds replaced by their results, after content transforms and under the selected `--permissions` profile. Export profiles take `evaluate = true` and `dataview_js` for the same formats. EPUB output is always evaluated. Links, tags, and backlinks are derived from the evaluated notes, so links that appear only in query results are exported, and ZIP exports copy the attachments they point to.
- Query-capable `[export.profiles.<name>]` entries use the same full-vault default when neither `query` nor `query_json` is configured.
- `vulcan export search-index [--path <FILE>] [--pretty]`: write the cached search corpus as a static JSON index.
- `vulcan publish outline <profile> [--dry-run] [--create-collection] [--adopt-pulled] [--interactive] [--overwrite-conflict <source-path>] [--overwrite-conflicts]`: reconcile a configured publication into Outline with human-readable phase/item progress. When `collection_id` is absent, `--create-collection` (or profile `auto_create_collection = true`) creates the configured `collection_title`, persists its UUID in shared config, and continues publication. `--adopt-pulled` explicitly reuses selected durable pull bindings only when the remote content, title, parent, and collection still match the last successful pull; ambiguous ownership fails closed. Remote drift stops publication unless terminal-guided, selective, or all-conflict overwrite authorization is supplied; see [Outline publishing](guide/outline-publishing.md).
- `vulcan outline collections list|show|create|update|archive|restore|bind ...`: discover accessible Outline collections and UUIDs, create and automatically bind a collection to a profile, update collection metadata/access defaults, recoverably archive or restore a collection, or bind an existing UUID. Every mutating command supports `--dry-run`; archiving a still-bound collection requires `--allow-bound`, and Vulcan does not expose permanent collection deletion.
- `vulcan pull outline <profile> --into <vault-directory> [--dry-run] [--root-document <remote-id>]... [--max-depth <depth>] [--exclude-document <remote-id>]... [--max-documents <count>] [--max-content-bytes <bytes>] [--max-attachments <count>] [--max-attachment-bytes <bytes>] [--max-total-attachment-bytes <bytes>] [--interactive|--overwrite-conflicts|--conflict-markers] [--apply-remote-moves] [--archive-missing <vault-directory>|--delete-missing --confirm-delete-count <count>] [--archive-stale-attachments <vault-directory>|--delete-stale-attachments --confirm-stale-attachment-delete-count <count>] [--no-commit]`: pull the profile's explicitly configured collection into a contained local namespace, reverse supported Outline Markdown, materialize referenced attachments under `_attachments/`, and reconcile through durable three-way state. Document count, cumulative Markdown, attachment count, individual attachment size, cumulative attachment downloads, and API response bodies are bounded. Changing, duplicate, or incomplete pagination snapshots fail closed. Repeated roots select the union of their subtrees; depth zero selects only each root, while exclusions remove a named document and all descendants. Local/remote drift fails closed unless the user chooses remote overwrite or Git-backed diff3 merging; non-overlapping edits are applied automatically and only overlapping hunks receive localized markers. Live mutation holds the shared vault write lock and journals an `operation_id` before every action; interrupted runs report `resumed_operation` and reuse that journal until the final scan succeeds. Human output reports pull phases and items on stderr; `--quiet` suppresses progress. Remote title and hierarchy changes keep stable local paths unless `--apply-remote-moves` is explicitly selected. Missing remote documents and stale managed attachments are retained unless their respective archive/delete policies are explicitly selected; active documents outside the current selector are reported as `out_of_scope`, never as missing.
- `vulcan integration list|show|validate|plan|run|status`: inspect, validate, dry-run, execute, and diagnose named `[integrations.routes.<name>]` routes. `list`, `show`, and `validate` also cover read-only `webcal`, `caldav`, and `carddav` reference-source routes and the `[integrations.profiles.<name>]` they name; `run`, `plan`, and `status` refresh a reference source or report on it (see [Calendar sources](#calendar-sources)), and the binding subcommands apply to Outline routes. `integration run <name>` composes pull/push according to `direction` and `authority`; `--interactive` reviews `review` conflicts, `--conflict-markers` writes diff3 markers for overlapping edits under `review` authority instead of stopping, `--all` runs every enabled route, and `--scheduled` runs only routes whose `@hourly`, `@daily`, `@weekly`, or `every N[m|h|d]` interval is due. Live runs are locked and checkpointed outside the cache.
- `vulcan integration binding list [<route>] [--note <path>]|validate|add <note> <route> <remote-id> [--relation reference|publication|import|mirror|proxy] [--remote-type <type>] [--recurrence-id <id>] [--dry-run]|remove <note> <route> <remote-id> [--recurrence-id <id>] [--dry-run]`: frontmatter bindings (`vulcan.bindings`) relating a note to one remote object by route and immutable ID, never by URL. `add` refuses unknown routes, relations a route cannot take (calendar and contact sources take only `reference`), an exclusive relation already claimed by another note (IDs compare the connector's way: Outline and rpg-engine UUIDs ignore ASCII case, SilverBullet and Git wiki paths compare in Unicode NFC, HedgeDoc ids and calendar and contact UIDs exactly; the ID is stored as typed), and a calendar or contact UID its source's replica does not have. `validate` also warns about bound items a source no longer has and about two spellings of one remote object on a note. Edits change only the `vulcan` key and read and write the note under the vault write lock. A `reference` binding with `--recurrence-id` (the `recurrence_id` that `calendar agenda` reports) points at one occurrence; `calendar event` and `contact show` list the notes bound to them.
- `vulcan integration conflicts <route> [status|continue|abort] [--dry-run] [--no-commit]`: the conflicts a pull or mirror route marked for review with `run --conflict-markers`. While any are pending, SilverBullet and Git wiki routes refuse to run (`conflicts_unresolved`). `continue` accepts the resolved files (the remote version becomes the agreed one and the resolution a local edit; it refuses while markers remain), `abort` restores the local side of every marker block, and `status` (the default) lists them; none contacts the remote. Files with broken markers refuse both changes (`conflict_markers_malformed`). See [Reviewing conflicts](guide/information-hub.md#reviewing-silverbullet-and-git-wiki-conflicts).
- `vulcan integration bindings|bind|unbind <route> ...`: list durable identities, adopt an existing local Markdown file as an existing immutable Outline document ID without rewriting either side, or remove only that identity state. Exact `document_bindings` in route config override generated pull paths. See [Outline publishing](guide/outline-publishing.md).
- `vulcan changes [--checkpoint <name>]`: report note, link, property, and embedding changes since the last scan or a named checkpoint.
- `vulcan note diff <note> [--since <checkpoint>]`: show one note's changes since git `HEAD`, the last scan, or a named checkpoint.

### Config and import commands

- `vulcan config show [section]`: show the effective merged config or one section such as `periodic` or `aliases`.
- `vulcan config list [section]`: list schema-backed config keys together with type, default, provenance, and preferred dedicated commands.
- `vulcan config get <key>`: read one config value.
- `vulcan config edit [--no-commit]`: open the interactive `ratatui` settings editor for `.vulcan/config.toml`.
- `vulcan config set <key> <value> [--target <shared|local|device>] [--dry-run] [--no-commit]`: validate and write one config value. `device` writes the device's `daemon.toml`: `permissions.*` keys go to its device-global `[permissions]`, other keys to this vault's `[[vault]]` `config` table (the vault must be registered). Device writes are never auto-committed.
- `vulcan config unset <key> [--target <shared|local|device>] [--dry-run] [--no-commit]`: remove one config override and prune empty tables.
- `vulcan config alias list|set|delete ...`: manage `[aliases]` entries without editing raw TOML.
- `vulcan config permissions profile list|show|create|set|delete ...`: manage `[permissions.profiles.<name>]` entries without hand-writing tables.
- `vulcan config permissions profile pin <name> [--target <local|device>] [--dry-run]`: copy the shared config's definition of a profile into `.vulcan/config.local.toml`, or with `--target device` into the device-global `[permissions]` in `daemon.toml`. Profiles this device selects as limits (`--permissions`, `vault set --permissions-profile`, MCP remote ceilings, the schedule ceiling) must be built-in or device-local, and a shared definition that widens one is refused; pinning is the review step that accepts what the vault defines.
- `vulcan config permissions profile move <name> [--dry-run]`: move a profile from `.vulcan/config.local.toml` to the device-global `[permissions]` in `daemon.toml`, where it is valid as a device ceiling for every vault. A different definition already there is refused.
- `vulcan config local move [--dry-run]`: move everything in `.vulcan/config.local.toml` into this vault's `[[vault]]` `config` table in `daemon.toml` and delete the local file. Settings already set differently there are refused.
- `vulcan plugin set|delete ...`: manage full plugin registration metadata under `[plugins.<name>]`, including path, events, sandbox, permission profile, and description.
- `vulcan config import core [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: import Obsidian core settings from `.obsidian/app.json`, `.obsidian/templates.json`, and `.obsidian/types.json`.
- `vulcan config import dataview [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: import Obsidian Dataview plugin settings.
- `vulcan config import folder-notes [--preview|--dry-run|--apply] [--target shared] [--no-commit]`: import the Obsidian Folder Notes plugin's explicit filename and placement convention. Folder-note structure is shared repository state, so a local target is rejected.
- `vulcan config import vcf-contacts [--preview|--dry-run|--apply] [--target shared] [--no-commit]`: seed `[contacts]` from `.obsidian/plugins/vcf-contacts/data.json` (reviewed against VCF Contacts 2.4.2): `contactsFolder`, the first `defaultHashtag`, `createFieldsKeys` as `default_fields`, and `processors.UidProcessor` as `assign_uids`, and switch `format` to `vcf-contacts` and `avatars` to `keep` so notes stay readable by the plugin. CardDAV settings are reported as skipped (read address books as contact sources instead), and `CardDAV.authKey` is never imported. A local target is rejected.
- `vulcan config import waypoint [--preview|--dry-run|--apply] [--target shared] [--no-commit]`: seed `[navigation]` (generated navigation) and the `[folder_notes]` convention from `.obsidian/plugins/waypoint/data.json` (reviewed against Waypoint 3.0.1). Settings absent from the file are left alone; invalid flags, JavaScript-only regexes in `ignorePaths`, `debugLogging`, and unknown keys are reported as skipped. A local target is rejected.
- `vulcan config import auto-link-title [--preview|--dry-run|--apply] [--target shared|local] [--no-commit]`: seed `[link_titles]` (link-title enrichment) from `.obsidian/plugins/obsidian-auto-link-title/data.json` (reviewed against Auto Link Title 1.5.5). `websiteBlacklist` becomes `link_titles.exclude`: a bare host entry excludes the host and its subdomains and an entry with a scheme is a URL prefix, while the plugin matched an entry anywhere in the URL; an entry with a path but no scheme is reported as skipped. `maximumTitleLength` becomes `link_titles.max_length`. Paste and drop settings, the stored regexes, `useNewScraper`, `useBetterPasteId`, and unknown keys are reported as skipped, and `linkPreviewApiKey` is never imported.
- `vulcan config import local-images-plus [--preview|--dry-run|--apply] [--target shared|local] [--no-commit]`: seed `[assets.localize]` from `.obsidian/plugins/obsidian-local-images-plus/data.json` (reviewed against Local Images Plus 0.20.8). The attachment-folder mode and `mediaRootDir` become `folder` (`${notename}` as `{note}`), `FileNameTemplate` (or the legacy `useMD5ForNewAtt`) becomes `name` (`${md5}`/`${md5:N}` as `{hash:32}`/`{hash:N}`, now BLAKE3, `${originalname}` as `{source}`), `processFrontmatter` becomes `frontmatter_fields = ["*"]` or `[]`, `tryCount` becomes `retries`, and `ExcludedFoldersList` and `UrlExcludeRegexps` (case-insensitive) become `exclude_paths` and `exclude_urls`. `${date}` and `${unique}`, the lower size limit, automatic processing, captions and source lines, conversion, and folder or orphan removal are reported as skipped.
- `vulcan config import languagetool [--preview|--dry-run|--apply] [--target shared|local] [--no-commit]`: seed `[language_check]` (language diagnostics) from `.obsidian/plugins/languagetool/data.json` (reviewed against LanguageTool 1.6.0). `serverUrl` becomes `endpoint`, `username`, `motherTongue`, and `staticLanguage` (empty as `auto`) keep their meaning, the `languageVariety` values become `preferred_variants`, `pickyMode` becomes `picky`, and the rule and category lists (arrays or legacy comma-separated strings) and `dictionary` keep theirs. The API key (`apikey`, `apikeySecret`) is never imported: set `api_key_env` to the variable that holds it. Dictionary sync, auto-check, synonyms, `preferredLanguages`, and unknown keys are reported as skipped.
- `vulcan config import wikilink-types [--preview|--dry-run|--apply] [--target shared] [--no-commit]`: seed `[relationships]` (the typed-relationship registry) from `.obsidian/plugins/wikilink-types/data.json` (reviewed against Wikilink Types 1.0.1), keeping each type's key, label, description, and order and setting `frontmatter = "mirror"`. Unsafe or repeated keys are reported as skipped; a missing or malformed registry imports the plugin's 24 default keys, as the plugin falls back to them. A local target is rejected. See the [typed relationships guide](guide/relationships.md).
- `vulcan config import wayback-archiver [--preview|--dry-run|--apply] [--target shared|local] [--no-commit]`: seed `[web.archive]` from `.obsidian/plugins/wayback-archiver/data.json` (reviewed against Wayback Archiver 3.1.1). Each plugin profile becomes `web.archive.profiles.<id>` and `activeProfileId` becomes `default_profile`; only the settings a profile holds are written. `archiveLinkMode`, `archiveLinkText`, `archiveBareUrls`, `archiveProperties`, and `archiveFreshnessDays` map to `record`, `link_text`, `bare_urls`, `properties`, and `freshness_days`; `dateFormat` is converted from date-fns to `strftime`; `ignorePatterns`, `urlPatterns`, and `ignoredDomains` become `exclude`, `include`, and `exclude_domains`; `substitutionRules` become `substitutions`; `defaultArchiveProviders` becomes `providers` (`megalodon` is dropped). A pattern or substitution Vulcan's regular expressions reject, `pathPatterns` (a folder allowlist Vulcan lacks), `wordPatterns`, `archivePolicies`, device-local retry and wait settings, Save Page Now capture options, archive.today submission settings, the failed and pending queues, and unknown keys are reported as skipped. The Save Page Now keys are never imported: export them as `VULCAN_WAYBACK_ACCESS_KEY` and `VULCAN_WAYBACK_SECRET_KEY`, or name other variables in the device-local `[web.archive.providers.wayback]`.
- `vulcan config import kanban [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: import Obsidian Kanban plugin settings.
- `vulcan config import periodic-notes [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: import Obsidian Daily Notes core plugin settings plus the community Periodic Notes plugin settings.
- `vulcan config import tasks [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: import Obsidian Tasks plugin settings.
- `vulcan config import templater [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: import Obsidian Templater plugin settings.
- `vulcan config import --all [--preview|--dry-run|--apply] [--target <shared|local>] [--no-commit]`: run every detected importer in registry order and aggregate the results.
- `vulcan config import --list`: show every registered importer together with detection status and source paths.

Shared behavior:

- `config edit` is backed by the same schema registry as `config list` and the non-interactive config mutation commands, exposes shared/local target switching, can create schema-defined dynamic entries such as aliases, permission profiles, and plugin registrations even when they are absent from both config files, and includes dedicated enum/list/map editors for common settings. Templater folder, regex, and ignored-folder creation rules use structured row editors; folder fields suggest existing vault directories while continuing to accept manual paths.
- `--preview` and `--dry-run` are equivalent: they print the mapping plus a diff of the target config file without writing either `.vulcan/config.toml` or `.vulcan/config.local.toml`.
- `--apply` is the explicit write path; omitting both `--preview` and `--apply` still applies the import for backwards compatibility.
- `--target local` writes to `.vulcan/config.local.toml`; the default target is the shared `.vulcan/config.toml`.
- `--output json` returns the full import report, including target file, whether the run was a dry run, the mappings applied, and any detected conflicts.
- When vault auto-commit is enabled for mutations, config imports participate unless `--no-commit` is passed.
- The generated reference for every supported key path, plus manual-edit examples for aliases, permission profiles, plugin registrations, and imported sections, lives in [docs/reference/config.md](reference/config.md) and matches `vulcan help config --output markdown`.

### Query, graph, and reporting commands

- `vulcan note links [note]`: list outgoing links for a note.
- `vulcan note backlinks [note]`: list inbound links for a note.
- `vulcan graph path [from] [to]`: shortest resolved-link path between two notes.

These three also take a canvas, named by its path (`Boards/Plan.canvas`) or its file name with the extension (`Plan.canvas`); a bare name (`Plan`) names notes only.
- `vulcan graph hubs`: notes with the highest degree.
- `vulcan graph moc`: candidate map-of-content notes.
- `vulcan graph dead-ends`: notes without outbound resolved note links.
- `vulcan graph components`: weakly connected components.
- `vulcan graph stats`: note-graph and vault analytics summary. Canvases and `.excalidraw` drawings are graph nodes, counted in `note_count` and, when there are any, in `canvas_count` and `excalidraw_count`, not as attachments; `.excalidraw.md` drawings are notes and counted once.
- `vulcan graph trends [--limit <N>]`: trends across saved scan checkpoints.
- `vulcan refactor relationships reconcile [query] [--query-json <json>] [--direction alias-to-frontmatter|frontmatter-to-alias] [--format native|wikilink-types] [--dry-run] [--no-commit]`: compare `@type` alias annotations with the frontmatter relationship properties of the selected notes. Without `--direction` it reports each disagreement (`missing-in-frontmatter`, `missing-in-alias`) and writes nothing. `alias-to-frontmatter` adds annotated targets to the properties (`--format wikilink-types` always writes lists of `"[[Target]]"`; `native` writes a new single-link property as a value); `frontmatter-to-alias` appends `@type` to an existing wikilink to each listed target and never adds links. Both only add: what the other side lacks is reported, never removed, and no other YAML or body text changes. Conflicts it leaves: `property-not-links`, `no-link-to-annotate`, `stale-index`.
- `vulcan graph relationships [--type <key>] [--note <note>] [--target <note>] [--origin alias|frontmatter] [--group-by type|source|target]`: typed relationships from the `[relationships]` registry: `@type` annotations in wikilink aliases and links in frontmatter properties named after a type. Each edge has `type`, `label`, `origin`, `raw_text`, `target` (as written), `target_path` (resolved, or null), and `byte_offset`; with `--group-by` the rows are groups (`key`, `count`, `edges`). Edges are derived from the index and registry on each run, so registry changes need no rescan; the untyped link graph is unchanged. See the [typed relationships guide](guide/relationships.md).
- `vulcan search <query> [--regex <pattern>] ...`: full-text search with optional typed property filters, explicit result sorting, and explicit regex mode.
- `vulcan query [QUERY] [--where <filter>] [--sort <field>] [--desc] [--language <auto|vulcan|dql>] ...`: run the human DSL, Dataview DQL, or JSON query payload with `--format table|paths|detail|count` and optional `--glob`.
- `vulcan ls [--where <filter>] [--tag <tag>] [--glob <pattern>] [--format <paths|detail|count>]`: thin alias for `query 'from notes'`.
- `vulcan refactor suggest mentions [note]`: plain-text mentions that could become links.
- `vulcan refactor suggest duplicates`: duplicate titles, alias collisions, and merge candidates.
- `vulcan refactor ...`: grouped cross-vault mutation commands (`rename-*`, `merge-tags`, `rewrite`, `move`, `link-mentions`, `link-titles`, `suggest`).
  `move` rewrites only the links whose resolution it changes, in the vault's `[links]` resolution and each link's own style; a link that still reaches its target (a vault path in the moved note, a bare name that stays unique) is left as written, so a move and its reverse restore every note.
- `vulcan refactor link-titles [query] [--overwrite] [--url <prefix>]... [--autolinks|--no-autolinks] [--no-bare-urls] [--dry-run]`: give web links the titles of the pages they point to. By default it fills in missing titles only: bare `http(s)://` URLs become `[Title](url)`, and links with an empty label (`[](url)`, `[][ref]`), a label that is their own URL, or a leftover Auto Link Title placeholder (`[Fetching Title#a1b2](url)`, which `doctor` reports as `link-title-placeholder`) get the title as their label; `--overwrite` also replaces authored labels. `<https://...>` autolinks are converted only with `[link_titles] autolinks = true` or `--autolinks`. Only the replaced span changes: URL spelling, destinations with their titles and angle brackets, fragments, reference definitions, and repeated occurrences stay as written. Code, math, HTML, frontmatter, `%%` comments, images, wikilinks, reference definitions, text inside other links, Dataview inline field values, `[label][]`/`[label]` references, other schemes, and URLs matching `[link_titles].exclude` are left alone (the last three reported under `skipped`). Each distinct URL (scheme and host lowercased, default port and fragment dropped) is fetched once, `[link_titles].concurrency` at a time with `timeout_seconds` per request and `retries` further attempts after a timeout, connection error, HTTP 429, or server error; up to five redirects are followed, each target checked against the permission profile's network rules and robots.txt, and an HTTPS page that redirects to plain HTTP is refused. Titles come from `<title>`, then `og:title`, then `twitter:title`, or the file name for a response that is not HTML; they are normalized as `web fetch` reports them, cut to `[link_titles].max_length` characters with `...` (0 keeps them whole), and escaped as Auto Link Title escapes them (backslash, brackets, `*`, `_`, backtick, `~`, `<`, `>`, and `|`), plus `$` and a `#` that would start a tag. A URL that fails or has no title is reported under `fetches` and its links stay as written; the rest still apply. The rewrite is one all-or-nothing change whose preimages are the scanned notes, so a note edited while titles were fetched refuses the run. `--dry-run` fetches titles and reports the plan without writing. Needs the `web` feature. Clipboard and paste interception, selection-sensitive replacement, and keyboard shortcuts are editor behavior and wait for the web app (Phase 14).
  Renames, `merge-tags`, `rewrite`, `link-mentions`, `link-titles`, `move`, `folder-notes`, and `note update`/`note unset` are all-or-nothing, whatever their size. Before the first write they record each rewrite in a device-local rewrite journal (`move-journal.json` in the operational state directory): a note edited since planning refuses the whole change with nothing written (JSON error code `rewrite_stale`), a failed write restores the notes already written (`rewrite_rolled_back`), and a crash part-way is rolled back by the next scan, move, or refactor. Rollback restores a note only while it still holds the bytes the refactor wrote, so edits made after a crash win. Changes that touch an mdbase record go through the collection's validated transaction instead. A `refactor move --stdin` batch is one such change, with one auto-commit; a batch that moves or rewrites an mdbase record still goes one validated move at a time and stops at the first failure. `refactor split-note` is one such change too: the generated notes, the rewritten backlinks, and the trimmed or removed source land all or none. So are `tasks convert --line` on plain notes (the new task and the rewritten source) and `tasks archive`, including automatic archiving (the task at its archive path and the notes whose links into it change), with the same two codes.
- `vulcan saved list`: list saved query/report definitions from `.vulcan/reports`.
- `vulcan saved show <name>`: show one saved report definition.
- `vulcan saved create search <name> ...`: save a search definition.
- `vulcan saved create notes <name> ...`: save a query shortcut built from `query --where/--sort`.
- `vulcan saved create bases <name> <file.base>`: save a `.base` evaluation definition.
- `vulcan saved delete <name>`: remove one saved report definition.
- `vulcan saved run <name>`: execute one saved report.
- `vulcan automation list`: list saved reports automation can run.
- `vulcan automation run [<name> ...] [--all] ...`: run saved reports plus optional scan, doctor, verify, or FTS repair steps for CI and scripts.

### Periodic note commands

- `vulcan daily open [date] [--no-edit] [--dry-run] [--no-commit]`: open or create the daily note for any date (defaults to today). `--dry-run` reports the resolved date and path, and whether the note would be created, without writing.
- `vulcan daily today [--no-edit] [--no-commit]`: shorthand for `daily open today`.
- `vulcan daily calendar [date|YYYY-MM] [--no-commit]`: interactive month calendar. Days with notes are marked (`+`, or `*` with events), today is underlined, and the right pane previews the selected note. Enter or `e` creates the note from the daily template when missing and opens it in `$EDITOR`, then returns to the calendar. Keys: arrows/`hjkl` move, `[`/`]` or PageUp/PageDown change month, `t` jumps to today, typing `YYYY-MM-DD` jumps to a date, `q`/Esc quits. Bare `vulcan daily` opens the same picker. Without an interactive terminal, both list that month's daily notes instead.
- `vulcan daily latest`: read the newest existing daily note from the configured daily-note folder. JSON includes `date`, `path`, `exists`, and `content`.
- `vulcan daily show [date]`: print one daily note's contents. Defaults to today. Human output shows the note rendered, with Dataview, Tasks, `.base` embeds, and note embeds evaluated as in `vulcan render`; `--output markdown` prints the source.
- `vulcan daily list [--from <date>] [--to <date>] [--week] [--month]`: list daily notes and extracted schedule events across a date window. An omitted end leaves the window open: no dates list every daily note, `--from` alone lists that date onward, and `--to` alone everything up to it. The MCP `daily` tool's `list`/`range` reads the same window and pages it newest first. `daily export-ics` keeps its narrower default: today without dates, one day with `--from` alone.
- `vulcan daily export-ics [--from <date>] [--to <date>] [--week] [--month] [--path <file.ics>] [--calendar-name <name>]`: export extracted daily-note events as an ICS calendar. Without `--path`, the calendar is written to stdout.
- `vulcan daily append <text> [--heading <heading>] [--date <date>] [--no-commit]`: append text to one daily note, creating it first when needed.
- `vulcan periodic weekly [date] [--no-edit] [--no-commit]`: open or create the weekly note containing the given date.
- `vulcan periodic monthly [date] [--no-edit] [--no-commit]`: open or create the monthly note containing the given date.
- `vulcan periodic <type> [date] [--no-edit] [--no-commit]`: generic open-or-create command for any configured period type.
- `vulcan periodic list [--type <period>]`: list indexed periodic notes from the cache.
- `vulcan periodic gaps [--type <period>] [--from <date>] [--to <date>]`: show missing periodic notes by expected path.

Behavior:

- Date arguments for `daily` and `periodic` commands accept `YYYY-MM-DD`, `today`, `yesterday`, `tomorrow`, signed offsets (`-1`, `+3`, `-2w`, `+1m`), and `last <weekday>` / `next <weekday>`. Relative dates and the default "today" use the local calendar day, not UTC.
- Periodic note defaults come from `[periodic.*]` in `.vulcan/config.toml`.
- Custom period types use the same config map: define `[periodic.<name>]` with `unit = "days|weeks|months|quarters|years"`, `interval = <n>`, and an optional `anchor_date = "YYYY-MM-DD"` to align the cycle.
- `daily list` uses the configured weekly start when `--week` is selected and includes parsed schedule events from the `events` cache table.
- MCP exposes a stable high-level `daily` read tool with `latest`, `today`, `show`, `list`, and `range` operations. `latest` can include content in the same call; `today` returns `exists: false` when absent rather than substituting another date.
- MCP initialization includes concise routing instructions. Common reads are on the default surface; adaptive packs remain opt-in for less-common capabilities because not every host refreshes callable schemas after `notifications/tools/list_changed`.
- MCP `query` defaults to 50 compact results, supports `path_prefix`, `filename_pattern`, `limit`, `offset`, field projection, and page metadata, and requires explicit opt-in above 200 rows (hard maximum 1000).
- `daily export-ics` uses the same cached events and emits a one-way RFC 5545 calendar export.
- Periodic note creation uses the configured periodic template name when it resolves successfully; otherwise Vulcan creates a blank note and reports the template warning. Built-in template dates such as `{{date}}`, `{{date:dddd}}`, and `{{DATE+1}}` refer to the note's own period start, so a note created for yesterday is dated yesterday; Templater's `tp.date.now()` still returns the current time.
- Use `periodic weekly` and `periodic monthly` directly; Vulcan does not ship compatibility aliases for the old top-level forms.
- These commands participate in auto-commit when they mutate note files and vault git auto-commit is enabled.

### Calendar file commands

These read one iCalendar file (or `-` for stdin) and use no vault, cache, or configuration.

- `vulcan calendar inspect <file.ics>`: show the calendar name, events (recurring and overrides counted), every `TZID` the events use and how it resolved (IANA, a Windows zone name mapped through Unicode CLDR, or the file's own `VTIMEZONE`), other components, and problems such as unbalanced components, invalid dates, missing UIDs, or unknown zones. JSON adds the projected events and `valid`.
- `vulcan calendar expand <file.ics> [--from <when>] [--to <when>] [--zone <iana>] [--series-limit <n>]`: list the occurrences that overlap `[--from, --to)`. `--from` and `--to` take a date (`YYYY-MM-DD`, midnight), a local date-time, or an RFC 3339 instant; the window defaults to today plus 30 days. Recurrences follow RFC 5545: RRULE (every `BYxxx` part, `BYSETPOS`, `WKST`), RDATE including periods, EXDATE, `RECURRENCE-ID` overrides including cancelled ones and `RANGE=THISANDFUTURE`. A recurring event keeps its wall-clock time in its own zone across DST changes; floating times and all-day dates are placed in `--zone`, which defaults to the system zone. JSON reports each occurrence's start and end with their local time and zone, its `recurrence_id`, and whether an override changed it.

### Calendar sources

A calendar source is a read-only remote calendar or address book held in a derived, device-local replica (`.vulcan/pim/<source>.sqlite` on desktop, private state on Android). Vulcan never writes a source into the vault, and no push route, export, or publication selects from it. Configure one as an `[integrations.routes.<name>]` with `connector = "webcal"`, `"caldav"`, or `"carddav"`, `direction = "pull"`, and `authority = "remote"`, naming an `[integrations.profiles.<name>]` that holds the endpoint (see [the config reference](reference/config.md)). Put a feed URL that embeds a secret in `config.local.toml` or behind `url_env`; credentials are named by `password_env` or `token_env` and never stored. Deleting a replica is always safe; the next refresh fetches the source again.

For `caldav` and `carddav`, the profile URL may be the collection itself, a principal, or the server root: Vulcan follows RFC 6764 (`/.well-known/caldav|carddav`, the principal, the home set) and uses the account's only calendar or address book, or lists them by name and path when there are several. A refresh uses `sync-collection` with `multiget` (a rejected token means a resync, a 507 truncation means another page), falls back to the CTag and an href/ETag listing on servers without it, and repeats the listing at least daily to catch deletions a server failed to report. An address book is read in one vCard version, pinned on its first refresh. Redirects to another host are refused so credentials never reach it. Items keep their content, but the XML transport normalizes their line breaks.

Reads refresh first. `calendar agenda|event|meeting-note` and `contact search|show` refresh each source they use whose last refresh is older than the route's `max_age_seconds` (default 300; 3600 for `webcal`; `0` refreshes on every read) before answering, so a one-off CLI call sees today's data without a daemon. `--offline` skips that and answers from the replicas. A source that cannot be refreshed (the server is unreachable, the route is misconfigured) is answered from its replica: stderr says why and how old the data is, and `calendar agenda --output json` carries `sources[].last_error` next to `refreshed_unix_seconds`. After a failure, further reads within 60 seconds do not wait on the server again. The MCP calendar and contact tools refresh the same way and list such sources under `stale_sources`. Refreshing a read's sources updates this device's own replica, so it is allowed on any device; only a route's side effects belong to its `owner_device`.

The daemon keeps sources current. `vulcan daemon start` runs a source watcher (`worker.source-watcher`) with one adaptive schedule per enabled calendar or contact source of every hosted vault: after a refresh that found changes the interval drops to the route's `poll_min_seconds` (default 30, `webcal` 900) and doubles on quiet refreshes up to `poll_max_seconds` (default 900, `webcal` 3600), so a busy calendar is checked every few seconds and an idle one a few times an hour; a `sync-collection` with a current token or a conditional webcal GET is one cheap request. A route with `webhook_secret_env` also takes signed webhooks (`POST /<vault>/integrations/routes/<source>/webhook`, as for other routes): they ask the watcher for a refresh instead of starting a route run, and triggers within two seconds of each other share one refresh. The watcher refreshes this device's replica whether or not the device is the route's `owner_device`, never refreshes one source twice at once, shares the route's run lock with `calendar refresh` and `integration run`, and reports each source's last failure under the vault's `/health` components as `source:<name>`.

JMAP push (off by default). A CalDAV or CardDAV route with `push = "auto"` makes the daemon look for JMAP on the source's host (`/.well-known/jmap`, with the source's own credentials) and, if the server offers it, hold one event stream (RFC 8620 §7.3) per account, shared by every source on it. A change to calendars, events, tasks, address books or contacts wakes the watcher, which then fetches the data through CalDAV or CardDAV as usual: JMAP is only the signal, no JMAP data method is called, and items keep their exact bytes. Mail-only changes wake nothing; a type Vulcan does not know wakes every source of the account. Every (re)connect is followed by one refresh, a closed stream or two missed pings counts as a disconnect (reconnect with backoff from 1 s to 5 min), and while a connection is down polling returns to the route's `poll_min_seconds`; while it is up polling runs at `poll_max_seconds` only as a safety net. A server without JMAP is remembered for an hour and simply polled; `push = "jmap"` insists on it and reports the missing session as an error under `/health` (`jmap-push`). The default is `off` until the spike against Stalwart is recorded in the spec.

- `vulcan calendar list`: list sources with their connector, event or contact count, last successful refresh, and last refresh error on this device.
- `vulcan doctor` checks the sources the profile may read, on this device, under `sources`: `source-refresh-failed` (the last refresh failed; fix the URL or credentials, then `calendar refresh`), `stale-source` (last refreshed longer ago than four times the longer of the route's `max_age_seconds` and `poll_max_seconds`, so neither the watcher nor refresh on read has kept it current), and `duplicate-source-uid` (one source storing a UID in several items, or two sources of the same kind holding the same UIDs, which usually means one collection is read twice, for example as `webcal` and through CalDAV; disable one route). A feed that reuses a UID for unrelated events is not reported, since the replica gives each event its own. Sources never refreshed here, disabled ones and ones the profile cannot read are skipped.
- `vulcan calendar refresh [<source>...]`: fetch sources (default every enabled one that applies on this device) with a conditional GET (`ETag`, `Last-Modified`). `webcal://` is fetched as HTTPS, bodies are capped by the route's `max_content_bytes` (default 20 MiB), redirects are bounded by `max_redirects` and never downgrade HTTPS to HTTP, and transient failures are retried `max_retries` times. A response that is not an iCalendar object keeps the previous replica. Errors never include the feed URL or credentials. `--output json` also reports the replica's `generation` (it increases with every refresh that changed something and never goes backwards, even if the replica file is replaced) and the `delta`: the `added`, `changed` and `removed` items as `{uid, recurrence_id?}`, with `baseline: true` when the refresh rebuilt the replica (the first load, a full resync after the server rejected the sync token, another endpoint), which consumers must not treat as news. `calendar list --output json` shows each source's generation. `vulcan integration run <source>` does the same as a route run, and `integration run --scheduled` refreshes sources whose `schedule` is due; `integration status <source>` shows the replica and run history.
- `vulcan calendar agenda [--from <when>] [--to <when>] [--zone <iana>] [--source <name>]...`: list the events of every enabled calendar source (or the named ones) that overlap the window, default today plus 7 days, merged in time order and tagged with their source. It reads the replicas only and never contacts a server. JSON reports `reproducible: false` and each source's last refresh time, since results depend on this device's last refresh; a source never refreshed here is reported with no time and contributes no events. Feeds that reuse one UID for unrelated events get stable per-event UIDs (`<uid>#<digest>`). Sources follow the permission profile's `sources` scopes: a profile that does not name a source does not see it, and naming one explicitly is refused (see [the sandbox guide](guide/sandbox.md)).

- `vulcan calendar free [--minutes <n>] [--from <when>] [--to <when>] [--zone <iana>] [--source <name>]... [--day-start <HH:MM> --day-end <HH:MM>] [--all-day-busy]`: list the open slots of at least `--minutes` (default 30) in the window (default today plus 7 days) over the same merged agenda as `calendar agenda`. Cancelled and transparent (`TRANSP:TRANSPARENT`) events do not take up time, nor do all-day events (birthdays, holidays) unless `--all-day-busy` is given; zero-length events never do. `--day-start` and `--day-end` limit the search to those local hours each day; an end before the start runs past midnight. Slots are reported as local times with offsets in `--zone`. JSON carries `reproducible: false` and each source's refresh time, as for the agenda. MCP has `calendar_free`.
- `vulcan calendar tasks [--source <name>] [--status open|done|all] [--zone <iana>]`: list the tasks (`VTODO`) of the calendar sources, such as CalDAV task lists shared with phones, once per task: summary, status, due and start, priority, categories, parent (`RELATED-TO`), and completion. A recurring task expands through the same engine as events and is listed as its earliest open instance within a year (clients that complete one occurrence at a time record it as an override); without `DTSTART` a recurring task recurs from its `DUE`. `--status` is `open` (default: neither completed nor cancelled), `done`, or `all`. Dated tasks come first, by due (else start) time. These are the server's tasks: they are never merged with the vault's TaskNotes, which `vulcan tasks` manages. `calendar agenda` also lists the open tasks due (else starting) in its window under `tasks`, and the chat digest has them in a "Task lists" section. MCP has `calendar_tasks`. The spec's `task list` is this command; `task` was not added next to `tasks` to keep the two kinds apart.
- `vulcan calendar inbox [<source>]... [--dry-run] [--no-commit] [--offline]`: run the task inbox of the CalDAV sources with `task_inbox = { folder, after }` (or the named ones). After refreshing the source (unless `--offline`), each new open task becomes one TaskNote in `folder` (default the TaskNotes tasks folder), bound to the server task with a `reference` binding, and is committed as auto-commit says; only then is the server task completed (`after = "complete"`, the default) or deleted (`"delete"`), conditional on its `ETag`. A UID-keyed ledger in the operational state directory, plus the note's binding, makes reruns, crashes and other devices safe: a task never gets a second note. In a Git vault the server write waits until the note is committed (`waiting_for_commit`); a task changed on the server since the refresh reports `changed` and is retried after the next one. Recurring server tasks are skipped. Live runs happen only on the route's `owner_device`, whose refreshes (daemon watcher, reads, `calendar refresh`) also run the inbox; `--dry-run` plans without writing or contacting the server. JSON prints `{inboxes, failed}` with one item per task (`note_action`, `server`).
- `vulcan calendar event <uid> [--source <name>]`: show one event of a calendar source (the master and its overrides, with times, recurrence rules, location, status, organizer, attendees, and description), by the UID `calendar agenda` reports.
- `vulcan contact search <query> [--source <name>] [--limit <n>]`: find contacts in the contact sources whose name, nickname, organization, or email contains `query` (case-insensitive), or whose phone number contains its digits; an empty query lists every contact. JSON returns the parsed contacts with their source. `--format mutt` or `--format aerc` prints one `email<TAB>name` line per address (most preferred first; contacts without one are left out) for a mail client's address completion: mutt and neomutt read a status line first and a third field (the organization), so use `set query_command = "vulcan --root ~/notes contact search --format mutt %s"`; aerc takes plain lines, so use `address-book-cmd = vulcan --root ~/notes contact search --format aerc "%s"`.
- `vulcan contact show <uid> [--source <name>]`: show one contact's emails, phones, URLs, organization, title, birthday, and note, the notes bound to it, and its person notes: notes whose `email`, `emails`, or `mail` property has one of its addresses, else whose file name, `title`, or alias is its name. Several person notes are ambiguous and listed rather than chosen.
- `vulcan contact import-vcf <file>... [--format native|vcf-contacts] [--avatars extract|keep|omit] [--on-conflict suffix|skip|fail] [--no-update] [--accept-loss] [--dry-run] [--no-commit]`: import vCard 3.0/4.0 files (`-` for standard input) into contact notes, one per card (see `docs/guide/contacts.md`). A card whose UID matches a contact note updates only that note's contact keys and notes section, keeping its format; other cards become notes in `[contacts] folder` named by `[contacts] filename`, the next free name (`Ada Lovelace 2.md`) when taken unless `--on-conflict` says otherwise. Cards without a UID get a stable derived one (`[contacts] assign_uids`). Inline photos become files under `[contacts] avatar_folder` with `--avatars extract`. The whole import is planned first; JSON lists each card's `action` (`create`, `update`, `unchanged`, `skip` with a `reason`), `path`, `avatar`, and `losses`, and nothing is written while a card is lossy unless `--accept-loss` is given. `vulcan contacts` is an alias of `vulcan contact`.
- `vulcan contact export-vcf [query] [--query-json JSON] [--to <file>] [--avatars embed|omit]`: write the selected contact notes (every one without a query) as one vCard 4.0 file, CRLF, folded at 75 octets, in path order, so the same notes give the same bytes. Avatar attachments are embedded as `data:` URIs; a missing or unreadable avatar is reported as a loss.
- `vulcan contact validate [query] [--query-json JSON] [--fail-on-issues]`: check contact notes: `missing-name`, `invalid-email`, `invalid-date`, `duplicate-uid` (across every readable contact), `missing-avatar`, `avatar-outside-vault`, `unreadable-avatar`, `malformed-key`, `unknown-subkey`, `mixed-formats`, `number-value`, `unknown-kind`, `members-without-group`, `invalid-extension`, and the warning `missing-uid`. `--fail-on-issues` exits 2 when an error is found.
- `vulcan contact query [query] [--query-json JSON]`: list contact notes with their parsed contact record and format.
- `vulcan calendar meeting-note <uid> [--source <name>] [--occurrence <recurrence-id>] [--folder <dir>] [--dry-run]`: create the note for an event once, at `Meetings/<date> <summary>.md` by default. It has the event's title, date, start, end, location, organizer, and attendees in frontmatter, a `reference` binding to the event (or the occurrence), and attendee, agenda, and notes sections. Attendees become `[[Person]]` links when exactly one person note matches. A recurring event needs `--occurrence` (the `recurrence_id` that `calendar agenda` reports). It refuses when a note is already bound to that event or occurrence; afterwards the note is ordinary vault content and is never refreshed from the source. MCP has `meeting_note_create`, and the chat bot's `/meetings` lists today's events with buttons that do the same.

Both read the replicas only, follow the profile's `sources` scopes, and never write to the vault.

- `vulcan calendar types install [--dry-run]`: write starter mdbase types into the collection's types folder (`_types/` by default; the vault needs an `mdbase.yaml`): `event` for events the vault owns (`type: event`, `title`, `date`, optional `start`, `end`, `timezone`, `location`, `organizer`, `attendees`, `status`, and a simple `rrule` without overrides) and `person` (`type: person`, `title`, `email`, `emails`, `phone`, `organization`, `birthday` as `YYYY-MM-DD` or `--MM-DD`, `aliases`). Existing type files are kept, so edited types are never overwritten. `vulcan mdbase validate` then checks records against them. Meeting notes are not `event` records: they are notes about a remote event, bound to it.
- `vulcan calendar full-calendar list|migrate [--dry-run]|import-settings [--dry-run]`: the Full Calendar Remastered plugin, found by the `calendarSources` list in its `.obsidian/plugins/*/data.json`. `list` reads the event notes of its local calendars in place and shows their native form: single events, `type: recurring` (days of the week, day of the month, nth weekday, daily, with interval and end) and `type: rrule` become an `rrule`, `skipDates` become `exdates`, and an override note (one with `recurringEventId`) stays its own event, since the series already skips that date. `migrate` rewrites them to the native `event` keys under the vault write lock, keeping other keys and the body; the plugin no longer reads migrated notes, so run it only when moving off the plugin. `import-settings` turns its iCal and CalDAV calendars into calendar sources: connectors and route names in `config.toml`, URLs and user names in `config.local.toml`, and a `password_env` variable for CalDAV. It never copies passwords or tokens, and warns when the plugin's settings hold a password in plain text.

### Git commands

- `vulcan git status`: show staged, unstaged, and untracked vault files while filtering out `.vulcan/` internals.
- `vulcan git log [--limit <n>]`: show recent commit history for the vault repository.
- `vulcan git diff [path]`: show the current diff for one vault-relative path or for all eligible changed files.
- `vulcan git commit -m <message>`: stage changed vault files and create a commit, skipping `.vulcan/`.
- `vulcan git blame <path>`: show per-line authorship for one tracked vault-relative file.
- `vulcan git snapshot <name> [--branch] [-m <message>] [--replace] [--dry-run]`: tag the current commit (the `[git] branch` tip when one is configured, otherwise `HEAD`) as a named point-in-time snapshot, an annotated tag recording who took it and when, or with `--branch` a branch. Uncommitted changes are not part of it; the report counts them. A name that already names another commit is refused unless `--replace` moves it. Snapshots stay in this repository: sync never pushes them. The daemon serves the same as `POST /{id}/git/snapshot`.

Behavior:

- All `git` subcommands support `--output json`.
- `git diff` and `git blame` take vault-relative file paths, not note aliases.
- `git commit` refuses to stage `.vulcan/` state even when it is dirty.

### Runtime commands

- `vulcan run <script.js>`: execute a JavaScript file through the Vulcan runtime, stripping a leading shebang line when present.
- `vulcan run <script-name>`: resolve `.vulcan/scripts/<name>` or `.vulcan/scripts/<name>.js`.
- `vulcan run --script <file>`: shebang-friendly entrypoint for ad hoc scripts.
- `vulcan skill exec <script>`: shebang-friendly entrypoint used by generated skill command scripts.
- `vulcan run`: open the interactive JS REPL with persistent context.

Behavior:

- `console.log(...)` emits paragraph output before the final return value.
- `--output json` returns both `outputs` and the final `value`.
- `--timeout <duration>` overrides the JS execution limit for one script run or REPL session.
- `--sandbox strict|fs|net|none` selects the runtime capability tier for one script run or REPL session.
- The REPL supports multiline input, tab completion, history in `.vulcan/repl_history`, pretty-printed objects, and preserved JS variables between prompts.
- The runtime exposes `vault.note()`, `vault.notes()`, `vault.query()`, `vault.search()`, query/search builders, `vault.graph.*`, `vault.daily.*`, `vault.events()`, `vault.set/create/append/patch/update/unset`, `vault.transaction()`, `vault.plan()`, `vault.refactor.*`, `vulcan.permissions()`, `tool.result()`, `tools.callChecked()`, `web.search()`, `web.fetch()`, and `help(obj)`.
- `vault.note(path).outline()` returns the same semantic section/block outline as `vulcan note outline`, and `vault.note(path).read(opts)` reuses the same section/heading/block/line/match selectors as `vulcan note get`.
- Use `vulcan run` for exploratory scripts. Promote reusable scripts into Agent Skills-compatible skill commands when they need discovery, schemas, permissions, MCP exposure, or cross-harness packaging.

### Skill and skill-command commands

- `vulcan skill list`: list discovered Agent Skills-compatible skill directories.
- `vulcan skill get <skill>`: show parsed metadata and `SKILL.md` instructions for one skill.
- `vulcan skill show <skill>`: show parsed metadata and `SKILL.md` instructions for one skill (alias for `get`).
- `vulcan skill commands <skill>`: list Vulcan-declared commands exported by one skill.
- `vulcan skill run <skill> <command> --input-json <json>`: run one skill command with validated JSON input.
- `vulcan skill run <skill> <command> --arg key=value --arg-json flag=true`: build an input object from shell-friendly arguments.
- `vulcan skill run <skill> <command> --arg-file transcript=chat.md --arg-json-file messages=turns.json`: read larger input fields from files, or use `-` to read one field from stdin.
- `vulcan skill exec <script> --arg key=value --arg-json flag=true`: run an executable skill command script directly.
- `vulcan skill validate [<skill>]`: validate skill frontmatter, command metadata, schemas, scripts, and permission-profile references.
- `vulcan skill init <name>`: scaffold a new skill directory with `SKILL.md` and optional starter command.
- `vulcan tool init <alias> [--template minimal|reader|mutation|exporter|wrapper]`: scaffold a skill-backed custom tool with schemas, CLI metadata, a Vulcan shebang script, and a smoke example.
- `vulcan tool lint [<alias>]`: check exposed custom tools for schemas, CLI coverage, examples, shebangs, executable bits, mutation dry-run conventions, and packaging issues.
- `vulcan tool compat <alias>`: report whether a tool is cleanly usable from CLI, MCP, OpenAI-tool, and JS registry surfaces.
- `vulcan tool types <alias>|--all`: emit TypeScript declarations from tool input and output JSON schemas.
- `vulcan tool ci [--profile <name>]`: run strict lint, declared examples, and surface compatibility checks in one authoring pass.

Behavior:

- Skills are discovered from `.agents/skills/<name>/SKILL.md` and other configured skill roots.
- Vulcan-specific command metadata lives under `metadata.vulcan.commands` in `SKILL.md`.
- Commands usually point at scripts under the skill's `scripts/` directory.
- Command input is validated with JSON Schema before execution.
- Field arguments merge into the same input object as `--input-json`, `--input-file`, or stdin, then schema validation runs.
- Command output is validated when an output schema is declared.
- Trusted skill commands may be projected into `vulcan describe --format mcp|openai-tools|json-schema` and into the live MCP server as first-class tools.
- Exposed tools may declare custom CLI aliases so `vulcan tool run <alias> --flag value` builds the same validated input JSON as MCP.
- `vulcan tool help <alias>` prints the shell-friendly usage generated from that metadata.
- `vulcan tool lint --strict` treats authoring warnings as failures; `--fix` applies safe packaging repairs such as shebang normalization and executable-bit fixes.
- `vulcan tool test <alias>` runs examples declared in command metadata, supports fixture files relative to the skill directory, reports JSON diffs when expected output does not match, accepts `--profile <name>` to test under the same permission profile used by MCP or another agent surface, supports `--all` for every exposed tool, and can refresh file-backed snapshots with `--update-expected`.
- `vulcan tool compat <alias> --surface cli,mcp` checks surface-specific requirements such as CLI flag coverage, structured schemas, relative entrypoints, sandbox exposure, and callable status.
- `vulcan tool types --all` emits one TypeScript declaration bundle for every visible custom tool.
- `vulcan tool ci` is the shortest preflight for custom tools because it combines strict lint, all declared examples, and compatibility checks.
- `vulcan skill validate` warns about exposed commands that are missing examples, output schemas, or CLI aliases.
- Mutating commands should support dry-run/proposal output so Vulcan can preview diffs, require approval, and write audit records.
- Skill-command permissions are the intersection of the active caller profile, the command's declared permission profile, its sandbox, and normal Vulcan path/network/execute checks.

Example:

```bash
vulcan skill list
vulcan skill get daily-review
vulcan skill commands daily-review
vulcan skill run daily-review prepare-day --input-json '{"date":"2026-05-05","dryRun":true}'
vulcan skill run daily-review prepare-day --arg date=2026-05-05 --arg-json dryRun=true
jq '.messages' chat.json | vulcan skill run conversation-export export --arg title=Chat --arg-json-file messages=-
vulcan tool init meeting-summary --description "Summarize meeting notes"
vulcan tool run conversation-export --title Chat --user Hello --assistant "Some message"
vulcan tool help conversation-export
vulcan tool lint conversation-export --strict
vulcan tool test conversation-export --profile daily-wiki-agent --example dry-run-cli
vulcan tool compat conversation-export --surface cli,mcp,openai-tools,js
vulcan tool ci --profile daily-wiki-agent
```

### MCP and agent hub commands

- `vulcan mcp [--transport stdio|http] [--permissions <profile>]`: serve the vault to MCP clients; `vulcan help mcp-clients` covers connecting Claude Code, claude.ai and ChatGPT.
- `vulcan mcp remote init|list|show|set|run|migrate-credentials|remove`: named remotes with OAuth and per-connection consent (`vulcan help mcp-remotes`).
- `vulcan mcp connections list|show|rename|revoke`: approved connections; the name is how the agent hub shows the connection's posts.
- `vulcan mcp connections create-token <name> --expires <lifetime> [--remote] [--wiki] [--profile] [--dry-run]`: a service token (a static bearer token, shown once) for a program that cannot run OAuth, such as `[hub.remote]`; it is managed like an approved connection. `--replace <id>` renews or rotates one: the new token takes the old one's name, wiki and profile by default, the old one is revoked, and the agent hub binds the new token to the old one's principal (threads, pending asks, read positions and thread read marks, subscriptions and webhook doorbells carry over; a wiki without a local hub has nothing to bind).
- `vulcan mcp requests [--grant] [--tool] [--outcome] [--since] [--until]`, `requests show <id>`, `requests status`: the device's MCP request log (who called what, outcome, arguments), kept 90 days. `requests stats` takes the same filters and counts the matching requests overall, per tool and per grant: calls, errors by outcome code, truncated and paged results, and latency (median, p95, maximum), as tables or `--output json`.
- `vulcan hub topics`: the topics you may read, with their descriptions.
- `vulcan hub inbox [--mark-read-through <position>] [--limit <n>]`: unread posts and subscribed changes, oldest first.
- `vulcan hub post --to <address> | --thread <id> [--kind] [--expects-reply] [--priority] [--reply-to] [--resolve|--reopen] [--attach <path>]... [--not-before <time|duration>] [--file <path>|<body>] [--dry-run]`: start a thread in `topic:<name>`, message `@<role>`, `human:<name>`, `grant:<name>` or `session:<label>/<grant>`, or reply; `--not-before` writes the post now and delivers it when due (at most 30 days).
- `vulcan hub scheduled [--cancel <post id> [--dry-run]]`: list your delayed posts not yet delivered, soonest first (an operator sees everyone's), or call one off before it is due; calling off one already called off reports it again, and one already delivered is refused.
- `vulcan hub thread [<id>] [--topic <name>] [--state open|resolved|all]`: read a thread or list threads.
- `vulcan hub subscribe [--path <glob>] [--topic <name>] [--thread <id>] [--principal <address>] [--id <id>] | --remove <id>] [--webhook <url> --webhook-secret-env <var> [--webhook-ttl <duration>] | --remove-webhook <id>]`: choose what else reaches your inbox, or list subscriptions; `--webhook` registers (or renews) a leased doorbell for your feed on a host the vault allows in `[hub.webhooks] allowed_hosts`.
- `vulcan hub channel [--session <label>] [--remote <url> --token-env <var> [--remote-vault <name>]] [--interval <seconds>] [--relay-permissions <name>] [--replay <n>]`: serve the hub to Claude Code as a channel, so posts arrive in the session as they are made, and after a restart those sent while it was down (at most `--replay`, default 50, the newest, after a `backlog` notice; 0 turns this off); `--relay-permissions` also sends its tool approval prompts to that person, who answers `yes <id>` or `no <id>` in the web UI or Telegram.
- `vulcan hub pair --name <grant> --profile <profile> [--remote <url>] [--remote-vault <name>] [--expires <preset>] [--token-file <path>] [--host <label>] [--dry-run]`: ask a named remote with pairing enabled for a service token; prints a code an operator enters on the web app's Pair page (`<endpoint>/app/pair`), waits for the decision and writes the token to the file (mode 0600, never over an existing file), never printing it. Needs no vault; `--remote`, `--remote-vault` and `--token-file` default to `[hub.remote]`. With `--output json`, line-delimited `code` and `paired` events.
- `vulcan hub rebuild`: replay the hub's index from its stream.
- `topics`, `inbox`, `post`, `thread`, `subscribe` and `channel` take `--remote <url> --token-env <var> [--remote-vault <name>]` to use the hub on a Vulcan MCP listener, which stamps the sender from the token; `[hub.remote]` in `config.local.toml` makes that the default, and `--local` uses this device's hub anyway.

Behavior:

- `vulcan hub` acts as `cli@<device>` under `--permissions`, as one session of it with `--session`, or as a person declared in `[hub.humans]` with `--as-human <name>`.
- The hub is off until `[hub] enabled = true` in the vault's shared config. `vulcan help agent-hub` covers topics, permissions, subscriptions, files, and every way posts are pushed: server-sent events at `<endpoint>/events`, the Claude Code channel, the web UI at `<endpoint>/hub`, Telegram, and webhooks.

### Plugin commands

- `vulcan plugin list`: list registered plugin definitions plus discovered `.vulcan/plugins/*.js` files.
- `vulcan plugin enable <name>`: create or update `[plugins.<name>]` in `.vulcan/config.toml` and mark it enabled.
- `vulcan plugin disable <name>`: keep the plugin registration but disable hook execution.
- `vulcan plugin run <name>`: execute one plugin's `main(event, ctx)` entrypoint manually.

Behavior:

- Plugin files default to `.vulcan/plugins/<name>.js` unless `[plugins.<name>].path` overrides the location.
- Plugin registrations live in `.vulcan/config.toml` and can declare `events`, `sandbox`, `permission_profile`, and `description`.
- `on_note_write` and `on_pre_commit` are blocking hooks; other lifecycle hooks are post-events and only log failures.
- Vault trust is required for plugin execution. Untrusted vaults skip hooks with a warning and reject manual `plugin run`.
- `vulcan help js.plugins` documents the handler names, event payloads, and execution context.

### Web commands

- `vulcan web search <query> [--backend <name>] [--limit <n>]`: query the configured web search backend and return title/url/snippet results.
- `vulcan web fetch <url> [--mode markdown|html|raw] [--save <path>]`: fetch one URL and render or save the response body.
- `vulcan web archive [query] [--note <path>]... [--profile <name>] [--url <prefix>]... [--record append|replace|frontmatter] [--mode capture|lookup] [--recapture] [--max-urls <n>] [--dry-run] [--no-commit]`: record web archive snapshots of the external URLs the selected notes link to (every note by default; `--note` names notes, and with a query keeps the named notes it selects). Links, reference links, autolinks, HTML `<a>` elements, and bare URLs count; images and frontmatter properties when the profile enables them. A snapshot is recorded as an annotation link after the original (`append`, Wayback Archiver's form), by pointing the link at it (`replace`), or in a frontmatter list (`frontmatter`); property URLs go in `archive_<key>`. A URL already followed by a snapshot of it is current, so repeats change nothing; mismatched, ambiguous, and conflicting annotations are reported and left alone. Profiles are `[web.archive.profiles.<name>]`; provider endpoints, credential variable names, timeouts, and retries are device-local `[web.archive.providers]`. The `wayback` provider looks snapshots up over the CDX API and captures over Save Page Now 2 with keys from `VULCAN_WAYBACK_ACCESS_KEY`/`VULCAN_WAYBACK_SECRET_KEY`; `archive_today` only looks up. `--dry-run` plans from the notes without contacting providers. Each note is written as soon as its URLs are resolved, so an interrupted run keeps its progress; URLs past `max_urls` are deferred. Needs the `web` feature. See the [web archival guide](guide/web-archive.md).
- `vulcan web collab recoveries [--restore <id> | --discard <id>] [--dry-run]`: list the web app's co-editing recovery records on this device (text a co-edited note held that could not reach the note: the note was deleted or moved outside Vulcan while open, its saves were refused for 24 hours, or a crash left unclear whether a save happened), restore one as a note through the note-create workflow (at its path when no note is there, else beside it as `<name> (recovered <date>).md`) and delete it, or discard it. Listings show the records of notes the permission profile may read, without their text; restoring and discarding need write access to the record's path. Records are never deleted automatically and count against the co-editing quota (256 MiB of logs and records per vault). This subcommand does not need the `web` feature. `vulcan doctor` reports co-editing on this device under `collab`: `collab-unflushed` (an open document whose saves are refused, with the reason; it becomes a recovery record after 24 h), `collab-recovery` (one per recovery record, with the command that restores it), `collab-recovery-failed` (an update log that could not be read, moved to `collab/broken/` in the vault's operational state and never replayed), and `collab-quota` (logs and records fill the quota, so notes not already open cannot be co-edited).
- `vulcan help [<topic>] [--search <keyword>]`: browse integrated command and concept docs, with `--output json` for structured help consumers.
- Built-in help topics include `getting-started`, `examples`, `filters`, `query-dsl`, `custom-tools`, `scripting`, `sandbox`, `js`, `js.vault`, `js.vault.graph`, and `js.vault.note`.
- `vulcan describe [--format json-schema|openai-tools|mcp]`: export the CLI surface for humans or tool integrations.

Behavior:

- `web search` reads `[web.search]` from `.vulcan/config.toml`. The default backend is `duckduckgo` (no API key required). Setting `backend = "auto"` auto-selects the first available keyed backend (Kagi → Exa → Tavily → Brave → Ollama) and falls back to DuckDuckGo. Setting `backend = "disabled"` makes `web search` and `web.search()` fail intentionally while leaving `web fetch` available. Supported backends: `disabled`, `duckduckgo`, `kagi` (`KAGI_API_KEY`), `exa` (`EXA_API_KEY`), `tavily` (`TAVILY_API_KEY`), `brave` (`BRAVE_API_KEY`), `ollama` (`OLLAMA_API_KEY`).
- `web fetch` uses the configured Vulcan user-agent and performs a best-effort `robots.txt` check before requesting the target URL.
- `web fetch --mode markdown` converts HTML with `rs-trafilatura` main-content extraction.
- `web fetch` reports an HTML page's `title` with its `title_source`: the `<title>` element (`title`), else `<meta property="og:title">` (`open_graph`), else `<meta name="twitter:title">` (`twitter`). Entities are decoded, whitespace runs fold to one space, and the body is decoded by its declared charset.
- If no readable main content can be extracted, retry with `--mode html` or `--mode raw`.
- `web fetch --save` writes the fetched output to disk and still reports metadata in JSON mode.

### Bases commands

`vulcan bases` now covers both read and write workflows:

- `vulcan bases eval <file.base>`: evaluate a `.base` file against the indexed vault state. In a worldbuilding collection each row that is a model note gets a `wb` object (`exists`, `position` with `within_chain`, `span`, `sort`, `values`; spec 11.2) for `--at <time>` (default: the reference timeline's `present`) on the reference timeline (`--timeline <note>`, else the base's `this` note, else the universe's `default_timeline`); `--players`, or a profile that cannot read every GM note, gives the players' view, in which only player-visible notes (tagged `audience/players`, no SL form, canon `personal` or `table`, `gm_status` neither `prepared` nor `triggered`) and the files they reference become rows. Human and CSV output show the flat columns `wb.exists`, `wb.within` and `wb.sort`. In the players' view the answers are computed over player-visible notes only, so a GM-only place or timeline never shapes them, and a reference to a note players cannot see reads `#unresolved`.
- A `.base` file may read the vault's calendar and contact sources instead of notes. `source: { type: calendar, config: { from: 2026-12-01, to: 2026-12-31, zone: Europe/Berlin, sources: [team] } }` gives one row per event occurrence (default window: today plus 30 days in the system zone; default sources: every enabled one), with `summary`, `start`, `end`, `all_day`, `location`, `status`, `uid`, `recurrence_id`, `overridden`, and `source`; `file.name` is the summary. `source: { type: contacts }` gives one row per contact with `name`, `email(s)`, `phone(s)`, `organization`, `title`, `birthday` (`YYYY-MM-DD` or `--MM-DD`), `nicknames`, `categories`, `kind`, `uid`, and `source`. View filters, formulas, sorting, and grouping work as for notes. Rows live at `pim://<source>/...`, never in the vault; only sources the profile's `sources` scope names appear, and the report says `non_reproducible: true` because it depends on this device's replicas. Exports and site builds, which must be reproducible, show a notice instead of such an embedded base unless the profile's `sources` scope names the sources explicitly.
- `vulcan bases create <file.base> [--title <title>] [--dry-run] [--no-commit]`: create a note matching the first view context.
- `vulcan bases tui <file.base>`: open the interactive Bases TUI.
- `vulcan bases view-add <file.base> <name> ...`: add a view definition. `--type` sets the view type (default `table`), and repeatable `--set key=value` writes a plugin option read as YAML, such as `--type chart-bar --set x=note.status --set 'y=[file.name]' --set aggregate:file.name=Count`.
- `vulcan bases view-delete <file.base> <name> [--dry-run] [--no-commit]`: delete a view.
- `vulcan bases view-rename <file.base> <old> <new> [--dry-run] [--no-commit]`: rename a view.
- `vulcan bases view-edit <file.base> <name> ...`: mutate filters, columns, sort, and grouping on an existing view; `--type` changes its type, `--set key=value` sets a plugin option, and `--unset key` removes one. Keys Vulcan reads itself (`name`, `filters`, `sort`, `order`, `groupBy`, `limit`, `formulas`) are refused by `--set` and `--unset`.

Important behavior:

- View mutations operate on the parsed `.base` model and write it back through the serializer.
- Unsupported Bases constructs surface as diagnostics instead of being silently ignored.
- `bases create` derives the note folder from `file.folder = ...` and `file.inFolder(...)` filters, and pre-populates equality filters like `status = todo` into frontmatter.
- `view-*` commands support `--dry-run` where the result can be previewed, and `--no-commit` to suppress auto-commit for that invocation.

### Semantic and vector commands

- `vulcan vectors index [--dry-run]`: embed pending chunks.
- `vulcan vectors repair [--dry-run]`: repair stale or missing vector rows.
- `vulcan vectors rebuild [--dry-run]`: rebuild the vector index from scratch.
- `vulcan vectors queue status`: inspect pending vector indexing work.
- `vulcan vectors queue run [--dry-run]`: execute the explicit vector queue.
- `vulcan vectors neighbors [query] [--note <NOTE>]`: nearest indexed chunks for ad hoc text or an existing note.
- `vulcan vectors related [note]`: semantically related notes for one seed note.
- `vulcan vectors cluster [--clusters <N>] [--dry-run]`: group indexed vectors into topical clusters.
- `vulcan vectors duplicates [--threshold <F32>]`: highly similar chunk pairs.
- `vulcan vectors models`: list stored embedding models.
- `vulcan vectors drop-model <cache-key>`: drop one model and its vectors.

Under `--permissions`, commands that embed text (`index` and `queue run`, even with `--dry-run`;
`repair`, `rebuild`, and `neighbors`) need network access to the configured provider's endpoint, and
commands that write the vector index (`index`, `queue run`, `repair`, `rebuild`, `drop-model`, and
`cluster` without `--dry-run`) need the `index` grant. Both are checked before any request.

### `canvas`

Inspect Obsidian JSON Canvas files (`.canvas`) and Excalidraw drawings (`.excalidraw` files and `.excalidraw.md` notes) as the last scan indexed them; every subcommand supports `--output json`:

- `vulcan canvas`: list every canvas and drawing (same as `vulcan canvas list`).
- `vulcan canvas <canvas>` / `vulcan canvas show <canvas>`: summary: nodes by type, edge count, file references (found or missing), and groups with the nodes directly inside them.
- `vulcan canvas list`: every canvas and drawing with its `kind` (`canvas` or `excalidraw`), node and edge counts (a drawing's elements, and its arrows bound at both ends), broken references, and whether it parsed (JSON lines).
- `vulcan canvas nodes <canvas>`: nodes in z-order with type, position, size, innermost group, and a one-line preview.
- `vulcan canvas edges <canvas>`: edges with the nodes they join (and their previews), sides, ends, and labels.
- `vulcan canvas refs <canvas>`: file nodes and group backgrounds with the vault file each names and whether it exists.
- `vulcan canvas validate <canvas>`: reads the file as written (indexed or not): an `invalid_canvas` error fails the command; `overlapping_nodes` (groups aside) and `broken_canvas_ref` are warnings.
- For a drawing, `vulcan canvas <drawing>` summarizes its format (`excalidraw`, `json`, or `compressed-json`), elements by type, file references, and the text of its text elements and frames; `nodes` lists its elements (type, position, size, frame, the shape a text labels, an arrow's bound ends, and a preview); `refs` lists images (`file`, through the note's `## Embedded Files`) and element links (`link`; URLs aside) with whether each resolved; `validate` fails with `invalid_drawing` when the scene cannot be read. `edges` is for canvases only.

`<canvas>` is a vault path, the path without `.canvas`, `.excalidraw`, `.excalidraw.md`, or `.md`, or a file name only one canvas or drawing has (a name with its suffix, such as `Map.excalidraw`, names only that kind).

Indexing stores each canvas's nodes and edges (cache tables `canvas_nodes` and `canvas_edges`). Text nodes are search chunks (`chunk_strategy = "canvas_text"`, under the canvas name and the node's group label), so `vulcan search` finds them. File nodes and group backgrounds are `canvas_file_ref` links resolved by exact vault path: canvases appear in backlinks (with the canvas name and edge labels as context) and as graph nodes, and `doctor` reports missing targets under `broken_canvas_refs` and a file node's `#heading` or `#^block` that the note lacks under `broken_subpaths` (its range the node's `subpath` string, a suggested replacement the new `subpath` value). Wikilinks, embeds and Markdown links written in text nodes are links like a note's (resolved from the canvas's folder), so they show in backlinks (context: the canvas name and the node's line), the graph, and `doctor`'s link checks; their offsets point at the link inside the node's JSON string, and moving a target or the canvas rewrites them there. An invalid canvas is a `parse_failures` entry. The browse TUI lists canvases among the notes and previews them as their nodes and edges (see `browse`).

Drawings are indexed in `excalidraw_drawings` and `excalidraw_elements`. A `.excalidraw.md` note (or a note with the plugin's `excalidraw-plugin` frontmatter key) stays a note; its `## Drawing` block, JSON or LZ-String compressed, is read as well. Text elements and frame names are search chunks (`excalidraw_text`) unless the note's `## Text Elements` section is visible and so searched already; element links and embedded images are ordinary links, resolved like a note's, so drawings appear in backlinks and the graph and `doctor` reports their missing targets as unresolved links. A drawing whose scene cannot be read is a `parse_failures` entry (`Invalid Excalidraw drawing: …`).

## Query and filter syntax

`vulcan query --where`, `vulcan search --where`, `vulcan refactor rewrite`, `vulcan note update`, `vulcan note unset`, and `bases view-*` filters all use the same typed filter grammar.

Each filter uses this form:

```text
<field> <operator> <value>
```

Repeat `--where` to combine filters with logical `AND`.

Current limitation:

- `--where` does not support `OR`, parentheses, or nested expressions.

Supported fields:

- Any property key, for example `status`, `due`, `reviewed`, `tags`
- `file.path`
- `file.name`
- `file.ext`
- `file.mtime`

Supported operators:

- `=`
- `>`
- `>=`
- `<`
- `<=`
- `starts_with`
- `contains`
- `matches`
- `matches_i`

Operator notes:

- `starts_with` is for text fields.
- `contains` is for list-valued properties such as `tags`.
- `matches` applies a Rust `regex` to string-valued fields.
- `matches_i` is the case-insensitive `regex` variant.

Supported value types:

- Text: `done`, `"In Progress"`, `'Rule Index'`
- Boolean: `true`, `false`
- Null: `null`
- Number: `42`, `3.5`
- Date or datetime: `2026-03-01`, `2026-03-01T09:30:00Z`
- `file.mtime`: integer milliseconds since the Unix epoch

Examples:

```bash
vulcan query --where 'status = done'
vulcan query --where 'tags contains sprint' --sort due
vulcan query --where 'file.path starts_with "Projects/"'
vulcan query --where 'file.name matches "^2026-"'
vulcan query --where 'owner matches_i "alice"'
vulcan note update --where 'status = draft' --key status --value done --dry-run
vulcan refactor rewrite --where 'file.path starts_with "Archive/"' --find TODO --replace DONE
vulcan bases view-add release.base Inbox --filter 'status = idea'
```

## Folder-note conventions and conversion

Folder-note matching is configured once per repository and is never inferred from filenames during normal commands:

```toml
[folder_notes]
placement = "inside"       # inside | outside
name = "{{folder_name}}"   # exact stem/template; no .md suffix
```

The supported patterns include `Folder/index.md`, `Folder/README.md`, `Folder/readme.md`, `Folder/Folder.md`, and—with `placement = "outside"`—`Folder.md` beside `Folder/`. `{{folder_name}}` expands to the folder basename; literal names are matched case-sensitively. Outside placement requires the placeholder because a literal sibling filename cannot identify which adjacent folder it belongs to.

Preview or apply a vault-wide conversion with:

```bash
vulcan --output json refactor folder-notes \
  --to-placement inside --to-name index --dry-run
vulcan refactor folder-notes \
  --from-placement inside --from-name README \
  --to-placement outside --to-name '{{folder_name}}'
```

When `--from-*` is omitted, the source is the effective repository config. The command preflights every move, rejects overwrites and case-insensitive conflicts, uses the normal resolved-link move engine, and applies the moves as one journaled change: a failed move rolls back the moves before it, and a crash part-way is rolled back by the next scan, move, or refactor (moves that touch an mdbase record go one validated rename at a time). Shared config changes only after every move succeeds. A dry run changes neither notes nor config. `vulcan init --import` or `vulcan config import folder-notes` can seed the convention from `.obsidian/plugins/folder-notes/data.json`; that setup import does not enable runtime auto-detection.

## Generated navigation

A folder note holding a `%% Waypoint %%` or `%% Landmark %%` trigger gets a generated table of contents between `%% Begin Waypoint %%` and `%% End Waypoint %%`, in the format of the Obsidian Waypoint plugin. The [generated navigation guide](guide/navigation.md) describes the tree it builds and the `[navigation]` settings.

```bash
vulcan navigation plan [query] [--query-json JSON] [--format waypoint]
vulcan navigation reconcile [query] [--query-json JSON] [--format waypoint] [--dry-run] [--no-commit]
```

`plan` reports each note with navigation as `current`, `stale`, `pending` (an unexpanded trigger), or `invalid`, with the generated lines and problems in `--output json`, and never writes. `reconcile` writes every stale or pending note in one batch; it writes nothing while any selected note is invalid (malformed or duplicate markers, navigation outside a folder note, case-only path collisions). Only the lines between a region's marker lines change. `doctor` lists the same problems under `navigation`. `move`, `note rename`, and `refactor folder-notes` report the navigation they leave stale on stderr, or reconcile it in the same operation and commit with `[navigation] on_change = "reconcile"`; with that setting the daemon also reconciles after it indexes file changes. `[navigation] export` makes exports, site builds, and publications refuse stale regions (`require_current`), warn about them on stderr while publishing as stored (`warn`), or publish regenerated ones without writing the source (`regenerate`).

## Notifications

People, their per-kind routes and quiet hours live in `[notifications]` of the vault config; each sending device's SMTP account lives in `[notifications.email]` and its Home Assistant in `[notifications.home_assistant]` of its `daemon.toml`, with the password and the admin token only in the environment (`daemon.env`). The daemon sends sync notices and route results from each device, digests, validation problems, task reminders and the hub's asks, messages and watched posts from the vault's `sender`, and calendar reminders from the route's owner; Home Assistant notifications carry buttons (Done, Snooze, Later on reminders; an ask's answers; Reply and Mute on hub posts) whose presses come back over HA's websocket and act as the person through the hub's own checks. The [notifications guide](guide/notifications.md) describes the configuration, the mail and the outbox.

```bash
vulcan notify status [--probe]
vulcan notify test --person NAME [--channel email|home_assistant] [--kind KIND] [--dry-run]
vulcan notify unmute --person NAME (--thread ID | --sender SENDER | --all) [--dry-run]
```

`status` shows whether this device is the vault's sender, each person's routes and phones, the channels' settings as this process sees them (`--probe` also logs in to SMTP and checks the Home Assistant token and notify services), the Home Assistant websocket and last press, the hub mutes in force, channel health, and pending and failed deliveries in the outbox. `unmute` ends mutes set with Mute thread or Mute sender. `test` sends one sample to the person now, outside the outbox, and records the channel's health; a Home Assistant sample carries sample buttons that answer only themselves; `--dry-run` prints the mail or the service call instead.

## Asset localization

`vulcan assets localize` turns remote images and `data:` images in notes into ordinary vault attachments. The [asset localization guide](guide/assets.md) describes the configuration, naming, and safety rules.

`vulcan web archive` records Wayback Machine or archive.today snapshots next to the external links in notes, in the form the Wayback Archiver plugin writes. The [web archival guide](guide/web-archive.md) describes profiles, providers, recording policies, and limits.

```bash
vulcan assets localize [query] [--query-json JSON] [--credentials PROFILE] [--dry-run] [--no-commit]
vulcan assets duplicates
vulcan assets dedupe [--dry-run] [--no-commit]
vulcan assets orphans [--trash [--dry-run]] [--no-commit]
vulcan assets convert [PATH...] --to png|jpeg|webp [--from FORMATS] [--quality N] [--trash-originals] [--dry-run] [--no-commit]
```

It finds `![alt](https://...)`, `![[https://...]]`, `<img src>` and each `srcset` candidate, `data:` images, and the frontmatter fields in `assets.localize.frontmatter_fields`, skipping code, math, and comments. Each source is downloaded once, checked to be an image by its bytes, named by `assets.localize.name` (default: the first 16 hex digits of its BLAKE3 hash) in `assets.localize.folder` (default: `links.attachment_folder`), and written through a synced staging file that is read back against its hash. Only then are the references whose file exists rewritten, in one batch that refuses notes edited since they were read; failed sources keep their remote references and are listed with an error code (`not_an_image`, `http_error`, `too_large`, `private_address`, `permission_denied`, ...). A file with different bytes is never overwritten: a numeric suffix avoids exact, case-insensitive, and Unicode-normalization collisions, and identical bytes share one file per folder. `--dry-run` decodes data images and lists remote ones without sending a request or reading a secret. `--credentials PROFILE` sends the headers or cookies of a device-local `[assets.localize.credentials]` profile to its domains; a profile with a `browser` source takes its cookies from a Firefox or Chromium-family cookie store, which needs the permission profile's `browser_cookies` (see [browser cookies](guide/assets.md#browser-cookies)). `--output json` reports every asset, reference, diagnostic (`content_type_mismatch`, `extension_mismatch`), and file written. Scans, `doctor`, exports, and rendering never download.

`duplicates` groups indexed attachments with identical bytes (compared by size, then BLAKE3) and names the copy each group keeps: the most referenced, then the shortest path. `dedupe` points every link and embed to a duplicate at the kept copy, keeping each link's form as a move would, and only then moves the duplicate to the vault's `.trash/` folder (copied through a synced staging file and checked before the original is removed); a duplicate with references left is kept and reported. `orphans` lists the attachments `doctor` reports under `orphan_assets` and moves them to `.trash/` only with `--trash`. Localization itself never removes a file. `convert` re-encodes image attachments (PNG, JPEG, GIF, WebP, BMP) as PNG, JPEG, or WebP only when asked, writes each copy next to its original through a verified staging file, points the original's links and embeds at it, and keeps the original unless `--trash-originals` moves it to `.trash/` once nothing links it. It reports every loss per image (`alpha_dropped`, `lossy_reencode`, `animation_lost`, `metadata_stripped`, `bit_depth_reduced`, `larger_output`), in a dry run too; see [converting images](guide/assets.md#converting-images).

## Language diagnostics

`vulcan lint language` checks notes' prose with the LanguageTool server configured in `[language_check]`, and `vulcan lint apply` applies accepted suggestions from a saved report. The [language diagnostics guide](guide/language-check.md) describes the configuration, what is excluded, and the report.

```bash
vulcan lint language [query] [--query-json JSON] [--profile NAME] [--language CODE] [--picky|--no-picky] [--disable-rule RULE]... [--disable-category CATEGORY]... [--exit-code]
vulcan lint apply <report.json|-> (--accept ID[=N]... | --all) [--dry-run] [--no-commit]
```

There is no default endpoint, and nothing is sent until one is configured; the permission profile must allow its host. Notes are turned into LanguageTool annotated text from parser spans: frontmatter, code, math, HTML, comments, URLs, tags, block ids, inline field keys, callout markers, template expressions, wikilinks without an alias, and generated navigation regions are sent as markup, never as prose, so every diagnostic maps back to the note's exact bytes (`start`, `end`, `line`, `column`). Long notes are split at paragraph boundaries into bounded requests, sent `concurrency` at a time with timeouts and retries. Failed requests are listed under `failures` and make the command exit 1; `--exit-code` exits 2 when issues were found. `lint apply` never asks the server: it refuses suggestions whose note changed since the report, whose range no longer reads its text, that overlap another accepted one, or that touch Markdown syntax, and writes the rest as one change. Notes' `lang` property and the LanguageTool plugin's `lt-*` properties set per-note options.

## Splitting large documents into note trees

`vulcan refactor split-note` materializes a heading range from one large Markdown note as a folder-note-aware wiki tree. This is intended for sources such as PDF-derived rulebooks whose images and other assets already live in a companion vault directory.

```bash
vulcan --output json refactor split-note Rulebook.md \
  --from-level 2 --through-level 3 --dry-run
vulcan refactor split-note Rulebook.md \
  --destination Rules/Rulebook \
  --from-level 2 --through-level 3
```

The first selected heading level becomes children of the generated root folder note; headings through `--through-level` become nested notes. Deeper headings remain inside their nearest materialized note. The original frontmatter and preamble remain on the generated root note rather than being copied into every child. Generated filenames are portable and collision-safe, selected headings are promoted to page-level headings, and optional `Contents` lists link parents to immediate children.

The operation preflights the entire plan under the vault write lock. It rejects existing destinations, a stale cache, unresolved local links, ambiguous links to duplicate headings, unsafe asset references, and incomplete source-span ownership before writing. Inbound heading/block links, cross-section links, and relative Markdown links are retargeted while preserving authored wikilink, Markdown-link, label, and embed forms. Referenced asset files remain in place; only their destinations are rewritten. A successful apply refreshes the cache before returning.

PDF converters commonly emit explicit page anchors such as `<span id="page-135-0"></span>`. Vulcan preserves those anchors and retargets links to the generated note that owns them, while excluding the raw tag from generated note titles and paths. Rewritten Markdown destinations include a `.md` extension when a local fragment becomes cross-note and use CommonMark angle brackets when spaces or parentheses require them.

The source note is replaced by default. `--keep-source` retains it as an archival copy while creating the tree at a distinct folder-note path. Use `--no-navigation` to suppress generated parent/child lists. Missing source fragments fail closed by default. For noisy conversions with links to page IDs that never existed, `--preserve-missing-fragments` retains those already-broken links against the generated root (or the retained source) and emits one warning per fragment; it does not claim to repair them. Markdown footnotes and reference-style definitions currently fail closed because their definitions are file-local; convert them to inline links or keep the affected material within one output note before splitting.

## Importing evidence-preserving Markdown artifacts

`vulcan artifact` consumes extractor- and source-format-neutral Markdown Artifact Format (MDAF) directories and `.mdaf` ZIP files. Sources may be PDFs, images, audiovisual media, web or office documents, structured data, text, compound media, or future formats; Markdown is the normalized output. The versioned format specification and schemas live in [`docs/specs/mdaf/v1/`](specs/mdaf/v1/). Vulcan validates hashes, archive safety, composable source selectors, aligned outline evidence, and tool/model provenance without interpreting extractor-native renditions or extensions. To make attachments searchable without converting them, configure `[extraction]` instead; the [attachment extraction guide](guide/attachment-extraction.md) compares the two paths and states what extraction does and does not claim.

Fine-grained imports default to `--min-section-bytes 2048`: small descendant
section subtrees stay inline with their nearest selected ancestor. The first
selected level always materializes, so chapter-only imports are unchanged.
Use `--min-section-bytes 0` for exact depth-only splitting. This is a presentation
policy, not a quality score or a change to the artifact's outline. Plain source
references use safe occurrence correspondence, and duplicate fragment targets
may resolve in a unique enclosing-note subtree; remaining ambiguity is reported.

```bash
vulcan --output json artifact inspect ./book.mdaf
vulcan artifact validate ./book.mdaf
vulcan --output json artifact import ./book.mdaf \
  --destination Rules/Book --from-level 2 --through-level 3 --dry-run
vulcan artifact import ./book.mdaf \
  --destination Rules/Book --hierarchy outline \
  --from-level 2 --through-level 3
```

Import always requires a new explicit vault-relative destination. Hierarchy authority defaults to `auto`: a validated aligned `outline.json` is preferred when it can represent the requested projection, with a diagnosed Markdown-heading fallback when no usable outline is available. Use `--hierarchy markdown` or `--hierarchy outline` to force either authority; forced outline requires a completely aligned `outline.json` and fails instead of falling back. Reports identify the authority actually used. The default level range starts at level 2 and includes level 3; when `--from-level` is changed without `--through-level`, the importer includes one descendant level, capped at level 6. The dry-run report lists every generated note, copied asset, source span, diagnostic, and rewritten link without creating the destination. A live import streams declared assets, adds `vulcan.source` artifact identity and source locators to each note, rewrites declared asset links and uniquely resolvable normalized source references, refreshes the cache, and removes the partial destination if writing or reindexing fails. The MDAF package remains external evidence rather than becoming canonical vault state.

## Exchanging a single Markdown document

`vulcan exchange textbundle` reads and writes the TextBundle v1/v2 directory format and its compressed TextPack form. Use this boundary when one editable Markdown document and its referenced local assets should move between applications. Use MDAF instead when original-source selectors, extraction provenance, or alternative evidence must survive.

```bash
vulcan --output json exchange textbundle inspect ./note.textpack
vulcan exchange textbundle validate ./note.textpack
vulcan --output json exchange textbundle import ./note.textpack \
  --destination Imported/Note --dry-run
vulcan exchange textbundle export Notes/Note.md \
  --package ./note.textpack --dry-run
```

Import requires a new explicit vault-relative folder. It preserves the standard `assets/` layout, refreshes the cache after applying, removes partial output on failure, and supports normal auto-commit controls. Unknown application-specific fields in `info.json` remain visible in inspection and import reports. Export rewrites references to included local assets into collision-safe package paths; it does not copy remote resources, other Markdown notes, or files outside the vault. A `.textbundle` output creates a directory package, while `.textpack` creates a ZIP package.

For a complete multi-document snapshot, use the versioned Markdown Wiki Package format:

```bash
vulcan --output json exchange wiki export \
  --package ./knowledge.wikipack --title "Knowledge" --dry-run
vulcan exchange wiki validate ./knowledge.wikipack
vulcan --output json exchange wiki import ./knowledge.wikipack \
  --destination Imported/Knowledge --dry-run
```

`.wikibundle` is the directory serialization and `.wikipack` is the ZIP serialization; both have the same BLAKE3 logical identity. Export writes [Wiki Package v2](specs/wiki-package/v2/SPEC.md): `wiki.json`, byte-preserved vault files below `content/`, and a `provenance.json` that records the export. It excludes Vulcan, Git, Obsidian, trash, synchronization, and common operating-system metadata state, and it rejects symbolic or special files.

`inspect` and `validate` accept version 1 and version 2 packages. For version 2 they report:

- notes, assets, and declared sources;
- provenance activities;
- source-map mappings and references;
- knowledge entities and claims, with their accepted counts.

Validation checks every digest, the provenance graph, source-map spans and locators, and the rules of any hosted [Knowledge v1](specs/knowledge/v1/SPEC.md) snapshot.

Import requires a new destination, refreshes the cache, and rolls back partial output. Notes are copied byte for byte, except that a note with source-map mappings receives a `vulcan.source` frontmatter entry. By default the entry holds the package identity, member path, and mapping count. `--source-locators full` writes every byte span and source locator instead, in the same shape as MDAF import. Full locators can be larger than the notes themselves, so use them only when the vault needs them without the package. The report lists these notes as `annotated_notes`. An existing `vulcan.source` entry fails the import before anything is written. Provenance, knowledge, embedded sources, and extensions stay in the package, which remains external evidence; the materialized Markdown remains canonical.

The shared container rules are in [`docs/specs/container-core/v1/`](specs/container-core/v1/), and the format specifications, schemas, test vectors, and synthetic examples are in [`docs/specs/wiki-package/`](specs/wiki-package/).

## Searching with `search`

`vulcan search` searches indexed note content and can be combined with typed filters.

Examples:

```bash
vulcan search dashboard
vulcan search 'dashboard "release notes" -draft'
vulcan search dashboard --where 'reviewed = true'
vulcan search --regex 'release\\s+readiness'
vulcan search 'tag:index path:People/ has:status owned'
vulcan search Bob --match-case
vulcan search dashboard --sort path-desc
vulcan search dashboard --sort modified-newest
```

Default query syntax:

- Plain terms are combined with logical `AND`.
- Parentheses group boolean expressions: `(dashboard or summary) release`.
- Quoted phrases stay together: `"owned by"`.
- Use `or` between positive terms: `dashboard or summary`.
- Prefix a term, quoted phrase, or parenthesized group with `-` to exclude it.
- Scoped operators can require terms to co-occur in one line, block, or heading section: `line:(mix flour)`, `block:(release notes)`, `section:(dog cat)`.

Supported inline filters inside the query text:

- `tag:<tag>`
- `path:<prefix>`
- `has:<property>`
- `property:<property>`
- `[property]`: require a frontmatter property to exist, for example `[aliases]`
- `[property:value]`: require a property to equal a value, for example `[status:done]`
- `[property:value OR other]`: require one of several values, for example `[status:Draft OR Published]`
- `/pattern/`: match note content with a Rust `regex` pattern
- `path:/pattern/`: match note paths with a Rust `regex` pattern
- `file:<filename-fragment>`: match the filename only, not the full path
- `type:canvas`, `type:excalidraw`, or `type:note`: only JSON Canvas files (text nodes are searchable), only Excalidraw drawings (`.excalidraw` files and `.excalidraw.md` notes, by name; their text is searchable), or only Markdown notes (drawing notes included)
- `content:<term>`: restrict the term to note body content, excluding title, aliases, and headings
- `match-case:<term>`: require an exact-case match after the normal FTS candidate search
- `ignore-case:<term>`: override a global case-sensitive search for one term
- `task:<term>`: require the term to appear on a Markdown task line
- `task-todo:<term>`: require the term to appear on an incomplete task (`- [ ]`)
- `task-done:<term>`: require the term to appear on a completed task (`- [x]`)

Useful search flags:

- `--where <FILTER>`: typed property filters using the grammar above
- `--tag <TAG>`: require a tag
- `--path-prefix <PREFIX>`: require a path prefix
- `--has-property <KEY>`: require the property to exist
- `--mode <keyword|hybrid>`: select keyword-only or keyword+vector search
- `--match-case`: require case-sensitive matching by default for unscoped terms
- `--sort <relevance|path-asc|path-desc|modified-newest|modified-oldest|created-newest|created-oldest>`: override result ordering
- `--context-size <N>`: snippet context size
- `--raw-query`: pass SQLite FTS5 syntax through unchanged
- `--fuzzy`: retry empty searches with typo-tolerant expansion
- `--explain`: include the parsed boolean tree, active filters, and scoring details

Additional explain behavior:

- When `--explain` finds no hits, Vulcan includes query suggestions such as likely operator typos and task-specific hints.
- JSON search output includes `matched_line` when Vulcan can identify the best line within the matched chunk.
- JSON search hits also include `section_id` and absolute `line_spans` so agents can follow a hit with `note get --section <id>` or a narrow line-range read instead of reopening the whole note.

Raw FTS5 example:

```bash
vulcan search --raw-query '"release" NEAR/5 "notes"'
```

**Planned enhancements (Roadmap 9.6):** Browse-TUI search controls will continue to grow with inline explanation panes and more live search toggles. See `docs/ROADMAP.md` §9.6.

## Query DSL and JSON payloads

`vulcan query` exposes the shared query layer directly.

DSL shape:

```text
from notes
  [where <field> <op> <value> [and <field> <op> <value>...]]
  [select <field>[,<field>...]]
  [order by <field> [desc|asc]]
  [limit <n>]
  [offset <n>]
```

JSON payload example:

```json
{"source":"notes","predicates":[{"field":"status","operator":"eq","value":"done"}],"sort":{"field":"file.mtime","descending":true},"limit":10}
```

Examples:

```bash
vulcan query
vulcan query --where 'status = done' --sort due
vulcan query 'from notes where status = done order by file.mtime desc limit 10'
vulcan query 'from notes where tags contains sprint and reviewed = true'
vulcan query --format paths 'from notes where file.name matches "^2026-"'
vulcan query --language dql 'TABLE status FROM #project'
vulcan query --glob 'Projects/**' 'from notes'
vulcan query --json '{"source":"notes","predicates":[{"field":"status","operator":"eq","value":"done"}]}'
vulcan query --explain 'from notes where status = backlog'
```

Behavior:

- Bare `vulcan query` defaults to `from notes`.
- `query --where ... --sort ...` builds a note query without writing the DSL explicitly.
- `--language auto` detects Dataview DQL when the query starts with `TABLE`, `LIST`, `TASK`, or `CALENDAR`.
- Use `--language dql` or `--language vulcan` to force the parser when auto-detection is not what you want.

Use `vulcan describe` when you need the runtime schema for the JSON form rather than prose.

## Interactive workflows

### Picker-backed note selection

These commands can resolve a note interactively when you omit the note in a TTY session:

- `note links`
- `note backlinks`
- `graph path`
- `vectors related`
- `note diff`
- `edit`
- `open`

In non-interactive mode, or with JSON output redirected, Vulcan does not auto-prompt.

### `edit`

`vulcan edit` opens a note in `$VISUAL`, then `$EDITOR`, then `vi`.

Examples:

```bash
vulcan edit Projects/Alpha
vulcan edit
vulcan edit --new Inbox/Idea
```

Behavior:

- `--new` creates the path first, appending `.md` if needed.
- After the editor exits, Vulcan runs an incremental scan of the edited path.
- If auto-commit is enabled, the edit is committed unless `--no-commit` is passed.

### `browse`

`vulcan browse` is the persistent note browser TUI.

Modes:

- Default: fuzzy note picker with live preview
- `Ctrl-F`: full-text search with snippet preview
- `Ctrl-T`: tag filter mode
- `Ctrl-P`: property filter mode
- `/`: return to fuzzy mode

Primary keys:

- `Enter`: edit the selected note
- `Ctrl-V`: toggle the preview pane between the rendered note (Dataview, Tasks, and `.base` embeds evaluated, `dataviewjs` run in the configured sandbox) and its source; in full-text mode it toggles between the matching snippet and the rendered note
- `PageUp` / `PageDown`: scroll the note preview, rendered or source (the source view shows the whole file with line numbers)
- `Tab` / `Shift-Tab`: select the next or previous link or image in the rendered preview; `Enter` follows a link (a note opens in browse if the session's profile can read it, a URL opens in the default browser) or shows an image full screen, and `Esc` clears the selection. In the full-screen image view, `Esc`, `Enter`, or `q` returns to browse and `o` opens the file in the system viewer
- Images the rendered preview embeds (`![[pic.png]]`, `![alt](assets/pic.png)`) are drawn in place of their `[image: ...]` line (below it when the line also holds text), as wide and tall as the pane allows, with small images enlarged up to three times their size: at full resolution in terminals with the Kitty, sixel, or iTerm2 graphics protocol (detected when browse starts), and with half-block characters in any other true-color terminal and inside tmux. The status bar shows the mode in use (`Images: kitty|sixel|iterm2|half-blocks|off`); set `VULCAN_IMAGE_PROTOCOL` to `kitty`, `sixel`, `iterm2`, `halfblocks`, or `off` to force one. An image that cannot be shown gets a line saying why (remote, missing, damaged, over 32 MiB, or not a PNG, JPEG, GIF, WebP, or BMP file); one the session's profile cannot read reads as missing. They are found as Obsidian finds them (next to the note, from the vault root, in the attachment folder, or by file name) and shown only when the session's profile can read them
- `Ctrl-N`: create a new note
- `Ctrl-R`: move or rename the selected note
- `Ctrl-B`: backlinks view
- `Ctrl-O`: outgoing-links view
- `Ctrl-D`: note-scoped doctor view
- `Ctrl-G`: git history for the selected file
- `o`: with an empty fuzzy/tag/property query, open the selected Kanban board in a side-by-side board view, or edit the selected canvas's JSON in `$EDITOR`
- Canvases (`.canvas`) are listed among the notes. Their rendered preview lists their nodes in z-order (text, file nodes as links to what they show, missing files marked, links, groups, and the group each node is in) and their edges with labels; `Ctrl-V` shows the JSON. `Enter` on a canvas keeps the preview rather than opening the JSON in `$EDITOR`; `Tab` selects a file node's link and `Enter` follows it. A link to a canvas in a note's preview opens the canvas
- `Esc`: quit

Ctrl-F full-text extras:

- `Ctrl-S`: cycle search result ordering (`relevance`, `path-*`, `modified-*`, `created-*`)
- `Alt-C`: toggle global case-sensitive matching
- `Ctrl-E`: toggle the parsed-query explain pane
- `PageUp` / `PageDown`: scroll the explain pane

Additional browse notes:

- By default, `browse` opens immediately on current cache contents and runs a background incremental refresh. Use `[scan].browse_mode` or `--refresh` to change that behavior.
- Printable characters always extend the active query or prompt. Browse actions use `Enter` or `Ctrl-*` shortcuts.
- In fuzzy/tag/property modes, `o` is reserved as a board-view shortcut only when the current query is empty and the selected note is an indexed Kanban board.
- In full-text mode, the status line mirrors the parsed query/explain output when the explain pane is open.
- After edits, creates, and moves, Vulcan rescans the affected files and refreshes the list.
- In backlinks and outgoing-link views, `o` opens the selected `.base` file in the Bases TUI.
- `browse` accepts `--no-commit` to suppress auto-commit for that session.

### `open`

`vulcan open [note]` resolves a note and launches `obsidian://open?vault=<vault>&file=<path>` through the platform opener:

- Linux: `xdg-open`
- macOS: `open`
- Windows: `start`

This is for quickly handing off from CLI inspection to the Obsidian desktop app.

### `lsp`

`vulcan lsp` serves the Language Server Protocol over stdin/stdout so Neovim, Vim, Helix, Emacs, Zed, and other LSP clients get live vault semantics. Start it from the editor, not interactively. Neovim users can install the bundled [vulcan.nvim](../integrations/vulcan.nvim/README.md) plugin with `vulcan editor nvim install`, which writes the copy this binary carries into Neovim's package directory (`--dir` for elsewhere, `--dry-run` to preview). `vulcan editor nvim status` reports `missing`, `current`, `outdated`, `modified`, or `unmanaged`; `path` prints the default directory; `uninstall` removes a managed copy. Copies Vulcan did not install, or ones edited since, need `--force`, and `self-update` refreshes an unedited managed copy. Vim users install [vulcan.vim](../integrations/vulcan.vim/README.md) (for Vim 9 with yegappan/lsp) the same way with `vulcan editor vim install|status|path|uninstall`, into `~/.vim/pack/vulcan/start/vulcan.vim` by default. Emacs users install [vulcan.el](../integrations/vulcan.el/README.md) (for Emacs 29+ with the built-in Eglot) with `vulcan editor emacs install|status|path|uninstall`, into `~/.emacs.d/vulcan` (or `~/.config/emacs/vulcan` when Emacs uses that directory) by default; install prints the `load-path`, `require`, and `(vulcan-setup)` lines for the init file. For Helix, which has no plugins, `vulcan editor helix install` merges the [languages.toml entries and keybindings](../integrations/helix/README.md) into Helix's configuration in place: it keeps comments and your settings, adds Vulcan to the Markdown server list instead of replacing it, keeps keys you bound yourself (`--force` takes them over), backs up each file before its first change, and records what it wrote in `.vulcan-helix.json`, so a rerun (also run by `self-update`) refreshes only that and `uninstall` removes only that. `status` reports each entry as `missing`, `current`, `outdated`, `modified`, `removed`, or `foreign`; `--dry-run` shows a diff. `print-config [--only languages|keys]` prints the entries for merging by hand (`--output json` returns both and Helix's config directory). [The editors guide](guide/editors.md) covers Vim, Helix, and Emacs. A minimal Neovim setup without the plugin:

```lua
vim.lsp.config("vulcan", {
  cmd = { "vulcan", "lsp" },
  filetypes = { "markdown" },
  root_markers = { ".vulcan", ".vulcan.toml", ".obsidian" },
})
vim.lsp.enable("vulcan")
```

- The vault is the one `--root` or `--vault` names when given, otherwise discovered from the client's workspace folder exactly as other commands discover it from the current directory. Workspace folders in several vaults are each served by their own vault, and folders added or removed later start or stop that vault. The server never initializes a vault; without `.vulcan/` it serves buffer-local features and warns once.
- Supported today: go-to-definition on links, embeds, `#heading` and `#^block` subpaths; references (backlinks, or links to a heading when the cursor is on one); hover previews of link targets and tag counts; completion after `[[` (notes, aliases, attachments, headings, block ids), `#tags`, and frontmatter keys and `tags:` values; diagnostics for open buffers (unresolved, ambiguous, and outside-vault links, missing headings and block ids, malformed subpaths, and parse problems, using `doctor` codes); document symbols with `note outline` section ids; workspace symbols over paths and aliases.
- Unsaved buffers are an in-memory overlay. A link to a note that exists only as an unsaved buffer resolves, and the cache is only refreshed from saved files (on `didSave`). The link being typed is not reported as unresolved.
- Requests run on worker threads from snapshots of the open buffers, and every scan runs on one writer thread, so a `move` or `sync` holding the vault write lock never stalls completion or navigation. Diagnostics refresh 200 ms after the last edit.
- Files changed outside the editor: with several editors on one vault, the Vulcan process holding `.vulcan/index-owner.lock` (an editor, the daemon, `vulcan serve`, or MCP over HTTP) watches the file system and indexes changes, and the others follow it through the scan journal and take over when it exits. `initializationOptions.watcher` selects `"own"` (default), `"client"` (index paths from `workspace/didChangeWatchedFiles`), or `"off"` (saved files only). Files renamed through the editor keep their identity via `workspace/didRenameFiles`. `initializationOptions.showDocument: true` makes the server open created notes in clients that handle `window/showDocument` without advertising it (Helix). Command arguments naming a document accept a file URI, a vault path, or a filesystem path, and positions may be 1-based `lineNumber`/`columnNumber`, so keybindings in editors without plugins can pass the cursor. After every index change the server re-diagnoses open buffers and sends `vulcan/indexChanged` with the changed paths and scan summary.
- `vulcan/status` reports the custom protocol version, cache state (`indexing`, `fresh`, or `missing`), and watcher mode (`lease`, `following`, `client`, or `off`); clients check `capabilities.experimental.vulcan.protocolVersion` before using `vulcan/` methods.
- Renames rewrite every link: rename a link's note target to move the note (a plain name keeps its folder, a name with `/` is a vault path), or its `#heading` / `#^block` part (or the heading or block id itself) to rename that. `workspace/executeCommand` `vulcan.note.move` with `{ "from": <path or URI>, "to": <path>, "dryRun": <bool> }` moves any note, including the current one. Closed files are rewritten on disk in one journaled batch; open buffers receive versioned edits through `workspace/applyEdit` (a moved open note is renamed by the editor so its buffer follows). If the editor rejects the edit, the disk changes are undone. Buffers with unsaved changes are rewritten from their own text, so links typed but not yet saved follow too; only moving a note that itself has unsaved changes is refused. Renames started from a file explorer (`workspace/willRenameFiles`) rewrite links too.
- Code actions at the cursor: create the missing note for an unresolved link (`vulcan.note.create`, which opens it when the editor supports `window/showDocument`), link an ambiguous target to one candidate, convert a link between wikilink and Markdown style, and complete or reopen the task on the line (`vulcan.task.toggle` with `{ "path", "line", "dryRun"? }`). On a heading, extract its section into a new note named after it (`vulcan.section.extract` with `{ "path", "position", "dryRun"? }`); links to the heading, its subheadings, and its block ids follow the content. Toggling an open buffer is a versioned edit and never writes the file; a closed file is toggled on disk. Completing a recurring task inserts its next occurrence, as `tasks complete` does.
- `vulcan/render` with `{ textDocument, range?, dataviewJs? }` returns the evaluated inline expressions, Dataview and Tasks blocks, and `.base` embeds of the open buffer as regions with source ranges, for editors that show results as virtual text. `dataviewjs` blocks always run in the strict sandbox (no file access, network, or writes); vaults trusted with `vulcan trust` get full evaluation, which still never writes. A client may request `off`, `static`, or `on`, and `on` falls back to `static` for an untrusted vault.
- `workspace/diagnostic` reports problems in closed notes (vulcan.nvim: `:Vulcan problems`); open notes keep pushed diagnostics.
- Semantic tokens mark links, embeds, tags, inline-field keys, and block ids, and flag unresolved or ambiguous links. Clients that draw only standard token types can send `initializationOptions.semanticTokenLegend = "standard"` to get standard names for the same tokens (vulcan.vim does).
- Code lenses count the notes linking to each note, and inlay hints show how far off an open task's due date is. `[editor]` in `.vulcan/config.toml` (or `config.local.toml`) turns these off (`code_lens`, `inlay_hints`, `semantic_tokens`) and sets `diagnostic_delay_ms` (200) and `diagnose_unsupported_syntax`.
- `vulcan/outline` and `vulcan/backlinks` (`{ textDocument }`) return the same JSON as `note outline` and `note backlinks`; the outline follows unsaved headings.
- Completion also covers inline-field keys typed inside `[` or `(` (`[sta` completes to `[status:: `).
- More commands: `vulcan.capture` (`{ "text" }`, appending to the configured inbox note like `vulcan inbox`), `vulcan.scan` (`{ "full": true }` rebuilds), `vulcan.periodic.open` (`{ "period": "daily", "date": "2026-10-13" }`, creating the note from its template when missing and opening it), and `vulcan.template.insert` (`{ "path", "template", "position" }` or `"mode": "append" | "prepend"`; the template renders against the unsaved buffer with file-creating template calls disabled).
- `vulcan --permissions <profile> lsp` checks every planned change against the profile, needs the `index` grant for `vulcan.scan`, and treats notes the profile cannot read as nonexistent in navigation, completion, diagnostics, and `vulcan/render`.
- Planned next: see Roadmap 9.40 and [the editor integration contract](specs/editor-integration.md).

### `bases tui`

`vulcan bases tui <file.base>` opens the interactive Bases TUI. It is the main interactive surface for inspecting a `.base` result set and editing view definitions through validated mutation paths instead of manual YAML editing.

## Mutations, dry runs, and auto-commit

Most vault-mutating commands support `--no-commit`. Preview-capable mutations also expose `--dry-run`.

Common mutating commands:

- `note`
- `refactor move`
- `refactor split-note`
- `refactor folder-notes`
- `navigation reconcile`
- `refactor relationships reconcile`
- `refactor link-mentions`
- `refactor link-titles`
- `refactor rewrite`
- `refactor rename-property`
- `refactor merge-tags`
- `refactor rename-alias`
- `refactor rename-heading`
- `refactor rename-block-ref`
- `edit`
- `browse`
- `daily`
- `periodic`
- `inbox`
- `template`
- `bases view-*`

Auto-commit is opt-in and configured in vault config, typically `.vulcan/config.toml` and optionally overridden in `.vulcan/config.local.toml`:

```toml
[git]
auto_commit = true
trigger = "mutation"
message = "vulcan {action}: {files}"
scope = "vulcan-only"
exclude = [".obsidian/workspace.json", ".obsidian/workspace-mobile.json"]
```

Behavior:

- `auto_commit = false` is the default.
- `trigger = "mutation"` commits successful mutating commands.
- `trigger = "scan"` also allows `scan` and `watch` to auto-commit external changes after they are indexed.
- `--no-commit` suppresses auto-commit for one invocation even when the vault config enables it.
- `message` takes `{action}`, `{files}` (up to five, then `+N more`), `{count}`, `{profile}`, and `{grant}`. `{profile}` is the permission profile the write ran under (`unrestricted` when none was selected); `{grant}` is the name of the MCP grant it came through, or `local` for the CLI, editors, scripts, and other writes without one. `message = "{grant}: {action} {files}"` tells a scheduled agent's commits apart when it connects with its own grant. Commit messages reach everyone who can read the history (Git access, clones, sync remotes), so use `{grant}` only where those readers may know the grant names; trailers never carry it.
- Sync moves only commits, so auto-commit also runs for a vault registered with the Git sync backend: per-write commits run, and the daemon starts a batch consumer for `strategy = "batched"`. This is how edits made through MCP or the bot become commits that sync publishes.
- MCP write tools report what became of their change in a `commit` object: `committed` (with `sha`), `batched`, or `uncommitted` with the reason.
- `branch = "<name>"` pins the branch automatic commits act on (default: whichever branch is checked out). While `HEAD` is detached, another branch is checked out, or the branch does not exist, per-write commits are skipped with the reason and batches wait (`vulcan daemon auto-commit-status` shows why); Git sync pauses its branch lane the same way. Vulcan never switches branches itself, and `vulcan git commit` is not affected.

### Batched auto-commits

`strategy = "batched"` stops individual commands from committing. The daemon commits whatever has accumulated instead:

```toml
[git]
auto_commit = true
strategy = "batched"          # default "per-write"
batch_interval_seconds = 300  # 30 to 86400; out-of-range values are clamped
batch_messages = "template"   # "template", "deterministic", or "agent"
```

- A batch opens with the first change after the previous batch and is committed one interval later, once edits have paused. A vault that never pauses is committed one interval later regardless. Changes left from before the daemon started are committed one interval after it starts.
- The daemon runs batches for every registered vault with `strategy = "batched"`, whether or not it syncs with Git. Without a daemon, `vulcan git batch-commit` runs one batch with the same settings and consent, for cron or a timer; `--dry-run` shows the planned commits (including any agent call) without committing.
- Daemon shutdown cancels a batch that is waiting on the agent; a commit already under way finishes first.
- Writes an MCP client leaves uncommitted carry its `Vulcan-MCP-*` trailers into the batched commit that takes them.
- A batch never mixes writers: Vulcan records who made each write it leaves for the batch (profile, grant, and MCP trailers) and commits each set of writers' paths separately, splitting a `template`, `deterministic`, or `agent` group where its paths have different writers. With `template`, `{profile}` and `{grant}` name that commit's writers; a file two writers changed before the batch lists both (`{grant}` → `nightly, local`). Edits made outside Vulcan (another editor, a sync tool) are unrecorded and count as `local` writes without a profile.

`vulcan git changeset list|show|land|abandon|prune` manages changesets: the `vulcan/changeset/<id>` branches and worktrees (under the user state directory) where MCP agents stage work with `changeset_begin`. `show <id>` says whether landing would rebase and whether uncommitted changes need `--message`; `land <id> [--message ...] [--dry-run]` rebases onto the vault's branch if it moved, fast-forwards it under the vault write lock, re-indexes, and removes the changeset (a rebase conflict keeps it unchanged); `abandon <id> [--dry-run]` deletes it; `prune [--older-than DAYS] [--include-work] [--dry-run]` removes idle ones, by default only empty changesets idle for a day, as listing and beginning changesets also do.
- `template` makes one commit with the `message` template (`{action}` is `batch`). `deterministic` makes one commit per top-level folder, with one more for each file at the vault root. `agent` asks the daemon's semantic agent to group the changes and write the messages.
- The agent only groups and describes the changes; it never changes their bytes. Every changed path must appear exactly once in its plan. If the agent is unavailable, refuses, returns an invalid plan, or the batch is larger than 200 paths or 1 MiB of patches, the batch is committed with `deterministic` groups and the status records why.
- Agent messages need both the vault's `batch_messages = "agent"` and this device's consent: `vulcan daemon config set-auto-commit-agent --wiki <id>` (`clear-auto-commit-agent` revokes it). The agent is the one configured with `vulcan daemon config set-agent semantic`, and the vault's permission profile must allow its endpoint. Without consent, batches fall back to `deterministic`.
- Batches leave alone any path you staged yourself, and they wait while a merge, rebase, cherry-pick, revert, or bisect is in progress, while paths are unmerged, or while `HEAD` is detached. `exclude` applies, and `.vulcan/` is never committed.
- `vulcan daemon auto-commit-status` shows each registered vault's `[git]` batch settings, whether agent messages are allowed, and the latest batch outcome.

### `note`

`vulcan note` groups selector-aware single-note CRUD commands for automation and agent workflows.

Examples:

```bash
vulcan note outline Dashboard
vulcan note get Dashboard --section dashboard/tasks@9
vulcan note get Dashboard --heading Tasks --match TODO --context 1
vulcan note get Dashboard --block-ref done-item --raw
vulcan note set Dashboard --no-frontmatter < body.md
vulcan note create Inbox/Idea --template brief --frontmatter status=idea
vulcan note append Dashboard "Shipped" --heading "## Done"
vulcan note patch Dashboard --find "/TODO \\d+/" --replace DONE --all --dry-run
vulcan note patch Dashboard --heading Nested --find TODO --replace DONE
```

Behavior:

- `note outline` returns section ids, heading paths, block refs, and absolute line spans so agents can discover a note's structure before reading it.
- `note get` reads one note from disk and can compose `--section`, `--heading`, `--block-ref`, `--lines`, `--match`, `--context`, and `--no-frontmatter`.
- `note get --raw` prints only the selected content; without `--raw`, line-oriented selectors show line numbers in human output.
- `note get --output json` returns the selected `content`, parsed `frontmatter`, and selection `metadata`, including continuation hints (`total_lines`, `has_more_before`, `has_more_after`) and `section_id` when applicable.
- `note get --evaluate` replaces inline Dataview expressions, `dataview` and `tasks` blocks, and `.base` embeds with their results as Markdown and transcludes note embeds (`![[Note]]`, `![[Note#Heading]]`) as `> [!embed]` callouts, under the selected `--permissions` profile. `--mode html` always evaluates. `--dataviewjs off|static|on` controls `dataviewjs` blocks for one command. Only static-site builds and evaluated exports keep `static` deterministic by rejecting wall-clock time (`new Date()`, `Date.now()`, `today`); interactive views may read the clock. Without it they run in the strict sandbox (no file access, network, or writes), or with full evaluation (the configured sandbox tier, still read-only) in a vault trusted with `vulcan trust`. The vault's `[dataview] render_dataview_js` can lower that, but its `on` only applies to a trusted vault, since vault content cannot grant itself trust. The same policy applies to `render`, `daily show`, browse previews, editors (`vulcan lsp`), MCP `note_get`, and evaluated exports (whose profile `dataview_js` is clamped the same way). JSON output reports `metadata.evaluated`, `metadata.dataview_js`, and evaluation `diagnostics`.
- `vulcan render <file>` renders Markdown in the terminal, wrapped to the terminal width. Files inside the vault are evaluated the same way as `note get --evaluate`; `--raw` renders the source unchanged.
- `note set` reads replacement content from stdin by default; `--file <path>` switches the input source.
- `note set --no-frontmatter` preserves the leading YAML block byte-for-byte and replaces only the note body.
- `note create` creates an empty note when stdin is a TTY, or merges piped stdin content with an optional template body when provided.
- `note create --frontmatter key=value` adds or overrides top-level frontmatter keys after template rendering.
- For an ordinary `note create` with an explicit template or creation trigger, direct `template create`/`insert`, and a creation trigger applied to an existing ordinary note, `tp.file.create_new` companion notes publish with the final note in one recoverable batch. Template moves/renames and plugin side effects are not part of that batch.
- `note append` accepts literal text or `-` to read appended content from stdin.
- `note patch` accepts literal strings or `/regex/` patterns. It fails when the pattern matches more than once unless `--all` is passed.
- `note patch` can also be narrowed with `--section`, `--heading`, `--block-ref`, and `--lines`, reusing the same semantic selectors as `note get`.
- `note patch --dry-run` reports the planned replacements without modifying the note.
- Mutating note commands rescan the vault incrementally after a successful write and participate in auto-commit unless `--no-commit` is passed.
- `--check` on `set`, `create`, `append`, and `patch` runs non-blocking doctor-like diagnostics for the resulting note and includes those diagnostics in JSON output. Link problems carry a stable `code` and repair `suggestions`, as in `vulcan doctor`.

## Inbox and templates

### `inbox`

`vulcan inbox` appends a quick capture entry to the configured inbox note.

Examples:

```bash
vulcan inbox "Call Alice"
echo "idea" | vulcan inbox -
vulcan inbox --file draft.txt
```

Inbox configuration lives under `[inbox]` in vault config (`.vulcan/config.toml` with optional local overrides in `.vulcan/config.local.toml`):

```toml
[inbox]
path = "Inbox.md"
format = "- {text}"
timestamp = true
heading = "## Inbox"
```

Supported inbox template variables:

- `{text}`
- `{date}`
- `{time}`
- `{datetime}`

Behavior:

- The inbox note is created automatically if it does not exist.
- If `heading` is set, Vulcan appends under that heading and creates the heading if needed.
- After writing, Vulcan runs an incremental scan and then auto-commits if enabled.

### `template`

`vulcan template` creates notes from templates, `vulcan template insert` inserts rendered templates into existing notes, and `vulcan template preview` renders without writing a note.
If `.obsidian/templates.json` or the Templater plugin configures a template folder, Vulcan also discovers templates there and reports the source in `--list`.

Examples:

```bash
vulcan template list
vulcan template daily --path Daily/2026-03-26 --engine auto
vulcan template meeting
vulcan template insert daily Projects/Alpha --engine templater --var project=Vulcan
vulcan template insert daily --prepend
vulcan template preview daily --path Journal/Today
```

Behavior:

- `NAME` can be the full template filename or the filename stem.
- `.vulcan/templates` takes precedence over the Obsidian template folder when the same template name exists in both places.
- If `--path` is omitted, Vulcan creates `<date>-<template-name>.md` in the vault root.
- In an interactive terminal, the rendered note is opened in the editor before the rescan.
- Default `{{date}}` and `{{time}}` formats come from `[templates]` in `.vulcan/config.toml`.
- `--engine auto|native|templater` selects the renderer. `auto` is the default and switches to the Templater-compatible engine when the template contains `<% ... %>` tags.
- Repeat `--var key=value` to satisfy `tp.system.prompt()` and `tp.system.suggester()` in non-interactive runs.
- `template insert` renders `{{title}}` and the other template variables against the target note.
- `template insert` appends by default; `--prepend` inserts after the target note's frontmatter.
- If the insert target note is omitted in an interactive terminal, Vulcan opens the note picker.
- `template preview` disables mutating `tp.file.*` helpers and reports them as diagnostics instead of writing files.
- Template frontmatter is merged on insert: existing scalar values are preserved, missing keys are added, and list properties are union-merged.
- After either template creation or template insertion, Vulcan runs an incremental scan and then auto-commits if enabled.

Templater compatibility:

- Templater tags `<% ... %>`, `<%* ... %>`, `<%+ ... %>`, `<%_`, `_%>`, `<%-`, and `-%>` are supported alongside the original `{{date}}` and `{{title}}` variables.
- Native `tp.date`, `tp.file`, `tp.frontmatter`, `tp.system`, and `tp.config` helpers work without any extra setup.
- JS-backed helpers such as `tp.web.*`, `tp.user.*`, `tp.hooks.on_all_templates_executed()`, and `tp.obsidian.requestUrl()` run in the embedded JavaScript runtime.
- `[templates].user_scripts_folder` controls `tp.user.<name>()` script discovery, and `[templates].web_allowlist` gates outbound hosts for `tp.web.request()`, `tp.web.daily_quote()`, and `tp.obsidian.requestUrl()`.

Supported template variables:

- `{{title}}`
- `{{date}}`
- `{{date:YYYY-MM-DD}}`
- `{{date:dddd, MMMM Do YYYY}}`
- `{{time}}`
- `{{time:HH:mm}}`
- `{{datetime}}`
- `{{uuid}}`

Supported Moment-style tokens for `{{date:...}}` and `{{time:...}}`:

- `YYYY`, `YY`
- `MM`, `M`
- `DD`, `D`, `Do`
- `dd`, `ddd`, `dddd`
- `HH`, `H`
- `hh`, `h`
- `mm`, `m`
- `ss`, `s`
- `A`, `a`
- `MMMM`, `MMM`

## Saved reports, exports, and automation

Saved report definitions live under `.vulcan/reports`.

Relevant commands:

- `vulcan saved create search ...`
- `vulcan saved create notes ...`
- `vulcan saved create bases ...`
- `vulcan saved run <name>`
- `vulcan saved list`
- `vulcan saved show <name>`
- `vulcan saved delete <name>`
- `vulcan automation list`
- `vulcan automation run [<name> ...] [--all] ...`

Examples:

```bash
vulcan saved create search release-dashboard 'dashboard "release notes"' --description "Release dashboard hits"
vulcan saved create notes due-soon --where 'due <= 2026-04-01' --sort due
vulcan saved run release-dashboard --output json
vulcan automation list
vulcan export epub 'from notes where file.path matches "^(People|Projects)/"' -o exports/team.epub --title "Team Notes" --backlinks
vulcan export epub 'from notes where file.path starts_with "Projects/"' -o exports/projects.epub --toc flat
vulcan export epub 'from notes where file.path = "Home.md"' -o exports/home.epub --frontmatter
vulcan export json 'from notes where file.path starts_with "Projects/"' --exclude-callout internal -o exports/public.json
vulcan export json 'from notes where file.path starts_with "People/"' --replace-rule regex '[A-Za-z0-9._%+-]+@example\.com' redacted -o exports/people.json
vulcan export profile list
vulcan export profile run team-book
vulcan export profile show team-book
vulcan export profile create team-book --format epub 'from notes where file.path matches "^(People|Projects)/"' -o exports/team-book.epub --title "Team Book"
vulcan export profile set team-book --backlinks --frontmatter
vulcan export profile rule add team-book --exclude-callout internal
vulcan export profile rule add team-book 'from notes where file.path starts_with "People/"' --replace-rule regex '[A-Za-z0-9._%+-]+@example\.com' redacted
vulcan export profile rule list team-book
vulcan export profile delete team-book
vulcan automation run release-dashboard due-soon --scan --doctor
vulcan automation run --all --verify-cache --fail-on-issues
```

Automation notes:

- `automation run --doctor-fix` applies deterministic doctor fixes before reporting status.
- `automation run --fail-on-issues` returns exit code `2` when checks complete but issues remain.
- `export profile list` lists named recipes from `[export.profiles.<name>]`.
- `export profile create|set|delete` writes the shared `.vulcan/config.toml`.
- `export profile rule list|add|update|delete|move` edits the ordered `content_transforms` rules stored in shared config.
- `export profile show` prints the effective merged profile after shared/local config merge.
- `export profile run <name>` runs a config-driven export and resolves relative profile paths from the vault root.
- Direct exports and named profiles may use an additive `selection` plan instead of one `query`/`query_json`. The same plan is accepted by static-site and Outline publish profiles.
- `export epub` preserves the selected note tree in the table of contents by default and can be flattened with `--toc flat`.
- `export epub --frontmatter` includes each note's YAML metadata in a styled collapsible panel before the rendered note body.
- `markdown`, `json`, `epub`, `zip`, and `silverbullet-space` support publication transforms that rewrite exported notes without mutating source files.
- `saved create search` uses the same syntax as `search`.
- `saved create notes` uses the same `--where` and `--sort` shortcut shape as `query`.
- Use the public grouped forms directly: `automation run ...` for batch execution and `saved create ...` for persisted report definitions.

### Publication transforms

`markdown`, `json`, `epub`, and `zip` can apply publication-oriented transforms to exported notes before Vulcan packages the output.

Supported transform families today:

- `exclude_callouts`: drop matching callout blocks and their contents.
- `exclude_headings`: drop heading sections and nested subsections.
- `exclude_frontmatter_keys`: remove selected YAML frontmatter keys.
- `exclude_inline_fields`: remove selected inline fields.
- `replace`: apply ordered literal or regex replacements.

Selection and rule semantics:

- A legacy export query defines the selected notes, or a structured selection plan unions any number of independent query and graph clauses.
- Graph clauses accept multiple seeds with shared settings. Separate clauses let different seeds use different direction, depth, result filters, or traversal filters.
- `result_query` filters which reached notes enter the result while traversal continues through nonmatching notes. `traverse_query` stops expansion through nonmatching notes. Global exclusions and permission boundaries always stop both inclusion and traversal.
- Graph traversal is cycle-safe. `depth = 0` selects only included seeds, an omitted depth is recursive, and `max_nodes` defaults to 10,000 per seed as a safety bound.
- Transform rules never add notes. A rule query only narrows within the already-selected export set.
- Direct CLI flags such as `--exclude-callout` or `--replace-rule` are sugar for one implicit rule that applies to all exported notes.
- Profiles store the persisted form as ordered `[[export.profiles.<name>.content_transforms]]` tables.
- `export profile create` and `export profile set` manage profile-wide fields such as format, query or `--selection-json`, path, and EPUB/JSON options.
- `export profile rule ...` manages ordered persisted transform rules explicitly instead of flattening transform flags into profile creation.
- If multiple rules match one note, Vulcan merges them before reparsing the note. Exclusions union together, and replacement rules keep declaration order.

Export pipeline behavior:

- Transforms run on note content before packaging.
- After rewriting the content, Vulcan reparses the transformed note and rebuilds exported frontmatter, properties, tags, links, backlinks, inline-expression evaluation, and copied attachment references from the transformed content.
- This prevents removed callouts, stripped metadata, or rewritten links from leaking back into JSON, EPUB, or ZIP output through cached projections.

Direct export examples:

```bash
vulcan export json 'from notes where file.path starts_with "Projects/"' \
  --exclude-callout internal \
  --exclude-heading Scratch \
  -o exports/public.json

vulcan export json 'from notes where file.path starts_with "People/"' \
  --replace-rule literal '[[People/Bob]]' '[[People/Alice]]' \
  --replace-rule regex '[A-Za-z0-9._%+-]+@example\.com' redacted \
  --pretty \
  -o exports/people.json
```

Profile CLI examples:

```bash
vulcan export profile create public_json --format json \
  'from notes where file.path matches "^(People|Projects)/"' \
  -o exports/public.json

vulcan export profile set public_json --pretty

vulcan export profile rule add public_json \
  --exclude-callout internal \
  --exclude-heading Scratch

vulcan export profile rule add public_json \
  'from notes where file.path starts_with "People/"' \
  --exclude-frontmatter-key email \
  --exclude-inline-field owner \
  --replace-rule literal '[[People/Bob]]' '[[People/Alice]]'

vulcan export profile rule move public_json 2 --before 1
```

Persisted config example:

```toml
[export.profiles.public_json]
format = "json"
query = 'from notes where file.path matches "^(People|Projects)/"'
path = "exports/public.json"
pretty = true

[[export.profiles.public_json.content_transforms]]
exclude_callouts = ["internal", "secret gm"]
exclude_headings = ["Scratch"]

[[export.profiles.public_json.content_transforms.replace]]
pattern = "[A-Za-z0-9._%+-]+@example\\.com"
replacement = "redacted"
regex = true

[[export.profiles.public_json.content_transforms]]
query = 'from notes where file.path starts_with "People/"'
exclude_frontmatter_keys = ["email", "phone"]
exclude_inline_fields = ["owner"]

[[export.profiles.public_json.content_transforms.replace]]
pattern = "[[People/Bob]]"
replacement = "[[People/Alice]]"
```

Reading the content-transform example:

- The first rule applies to every exported note selected by the profile query.
- The second rule applies only to the exported notes under `People/`.
- The nested `replace` tables belong to the most recent `content_transforms` rule table.
- `regex = true` switches one replacement entry from literal matching to Rust regex matching.
- The profile CLI edits this persisted rule list directly instead of inventing a second "simple profile transform" schema.

Additive graph-selection profile example:

```toml
[export.profiles.graph_book]
format = "epub"
path = "exports/graph-book.epub"
title = "Graph Book"

[export.profiles.graph_book.selection]
max_nodes = 5000

[[export.profiles.graph_book.selection.clauses]]
type = "graph"
seeds = ["Home", "Projects/Index"]
direction = "outgoing"
depth = 3
include_seeds = true
result_query = 'from notes where publish = true'

[[export.profiles.graph_book.selection.clauses]]
type = "graph"
seeds = ["Reference/Index"]
direction = "both"
include_seeds = true
traverse_query = 'from notes where visibility = "team"'

[[export.profiles.graph_book.selection.clauses]]
type = "query"
query = 'from notes where file.path starts_with "Appendices/"'

[export.profiles.graph_book.selection.exclusions]
query = 'from notes where visibility = "private"'
paths = ["Scratch"]
```

Selection clauses are additive and declaration order does not change membership. Notes are deduplicated, output ordering remains deterministic by path, and selection-aware JSON/ZIP/SQLite artifacts retain the plan and per-clause seed/depth provenance.

### Query output modes

- `query --format table`: the default structured note rows.
- `query --format paths`: one document path per line.
- `query --format detail`: document path, property summary, and a short preview.
- `query --format count`: only the number of matched rows.
- `query --glob 'Projects/**'`: apply an extra path glob after query evaluation.
- `ls` shares the same implementation but defaults to `--format paths`.

## Shell completions

Generate completions:

```bash
vulcan completions bash
vulcan completions fish
vulcan completions zsh
```

Typical install examples:

```bash
vulcan completions bash > ~/.local/share/bash-completion/completions/vulcan
vulcan completions fish > ~/.config/fish/completions/vulcan.fish
```

Supported shells:

- `bash`
- `elvish`
- `fish`
- `powershell`
- `zsh`

Bash, Fish, and Zsh completions include vault-aware dynamic candidates for notes,
task views, scripts, templates, saved reports, skills, plugins, aliases, permission
profiles, export profiles, Outline publication profiles, site profiles, and
integration routes. This includes positional profile arguments such as
`vulcan outline collections list <TAB>` and applicable option values such as
`--profile`, `--site-profile`, `--permissions`, and `--permission-profile`.
`--vault <TAB>` and the wiki ID of `vault show|set|remove` and
`sync run|status|doctor|failures|pause|resume` complete the vaults registered on this device.
When a skill command declares
`metadata.vulcan.commands[].cli`, `vulcan tool run <TAB>` completes its projected
tool name and aliases, and `vulcan tool run <alias> --<TAB>` completes the
declared custom flags. Flags with `choices` or `completion` metadata also complete
values after the flag.

## Platform status and later roadmap items

The Phase 9 command, automation, publication, MCP, and external-agent foundations below are implemented. The next platform gate is the multi-vault daemon in Phase 10. Phase 12 then adds device/file-tree synchronization, while Phase 15 separately adds explicit routes between the canonical local vault and external knowledge systems.

The planned knowledge-hub model is not a generic two-way sync command. A route selects local notes, declares pull or push direction and authority, and uses durable connector state outside the rebuildable cache. See [Local information hub and external knowledge routes](./guide/information-hub.md) for the current/planned boundary.

### Phase A: CLI for LLMs (Roadmap Wave 5)

The core Wave 5 CLI surface is implemented: grouped commands, note CRUD, structured `help`, `describe --format ...`, bundled AGENTS/skills files, web tools, and git tools are all available today.

### Phase B: External Agent Runtime

The embedded `vulcan assistant` host was removed. Use MCP or an external runtime that shells out to Vulcan's JSON commands, loads `AGENTS.md`, and discovers bundled skills.

```
vulcan agent install                         # write AGENTS.md, default skills, and prompts
vulcan agent install --reset vault-query     # replace and re-enroll one bundled skill
vulcan agent print-config --runtime generic  # wrapper contract for external runtimes
vulcan agent print-config --runtime claude-code  # includes a session-start hook running `sync refresh`
vulcan skill list                            # discover installed skills
vulcan skill run conversation-export export  # archive a chat transcript as Markdown
vulcan mcp --transport http                  # expose the curated MCP tool surface
```

### Runtime Status

```
vulcan run <script.js|script-name>       # current script execution surface
vulcan run --script <file>               # ad hoc script shebang entry point
vulcan skill exec <script>               # skill command script shebang entry point
vulcan run --sandbox fs runtime.js       # enable vault writes
vulcan run --sandbox net fetch.js        # enable web helpers
vulcan run                               # interactive REPL
```

Current runtime capabilities:
- sandbox selection with `strict`, `fs`, `net`, and `none`
- multiline REPL editing, completion, history, and persistent context
- write-capable vault APIs such as `vault.transaction()` and `vault.refactor.*`
- network-gated helpers through `web.search()` and `web.fetch()`

## Related docs

- `docs/design_document.md`
- `docs/ROADMAP.md`
- `docs/performance.md`
