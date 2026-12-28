# Vulcan

**A local-first information hub that makes Markdown searchable, queryable, and programmable.**

Vulcan turns an Obsidian vault or plain Markdown directory into a knowledge base you can work with from the terminal, scripts, and agent tools. Search your notes, query structured records, follow links, manage tasks, make precise edits, and publish selected content—all while keeping ordinary files as the source of truth. Obsidian does not need to be installed or running.

Knowledge bases remain Vulcan's focus. Registered directories have a versioned, device-local `knowledge` or `files-only` capability profile. `knowledge` remains the backward-compatible default; `files-only` lets the daemon manage a full Git working tree without indexing Markdown or running knowledge services. Both profiles currently use full-tree materialization. Selective materialization, partial clone, shallow-history handling, and selective LFS transfer remain planned in [12.20](docs/ROADMAP.md#1220-selective-materialization-and-large-repository-synchronization).

> **Pre-alpha:** Vulcan is moving fast and contains a large amount of LLM-written code. Treat it as experimental, keep backups, and use Git or another versioning system before pointing it at important vaults.

[Getting started](docs/guide/getting-started.md) · [Installation](docs/installation.md) · [CLI reference](docs/cli.md) · [Architecture](docs/design_document.md) · [Roadmap](docs/ROADMAP.md)

## What you can do today

### Work with a knowledge base

Search note text with full-text and optional semantic search; explore backlinks, outgoing links, and the note graph; find unresolved links and other diagnostics. Query frontmatter, tags, inline fields, and file metadata using Vulcan's query language, Dataview DQL, or Obsidian Bases views.

Read and patch individual sections of long notes, rename files with link rewriting, and preview bulk property edits and refactors. `vulcan render` and the terminal browser show notes with Dataview, Tasks, `.base` embeds, and embedded notes evaluated, and interactive Bases views complement the scriptable commands. Folder notes can carry generated tables of contents in the Waypoint plugin's format, kept current by `vulcan navigation reconcile` ([guide](docs/guide/navigation.md)). `vulcan assets localize` downloads remote and `data:` images into vault attachments and rewrites their references ([guide](docs/guide/assets.md)). `vulcan refactor link-titles` gives bare and untitled web links their pages' titles. Links can carry a type, written as `@supersedes` annotations or in frontmatter as the Wikilink Types plugin does, and `vulcan graph relationships` lists them ([guide](docs/guide/relationships.md)). `vulcan web archive` records Wayback Machine snapshots next to the external links in notes ([guide](docs/guide/web-archive.md)). `vulcan lint language` checks notes' spelling and grammar with a LanguageTool server you configure, and `vulcan lint apply` applies the suggestions you accept ([guide](docs/guide/language-check.md)).

### Edit in your editor

`vulcan lsp` serves a vault to any Language Server Protocol editor: link and heading navigation, backlinks, completion of links, tags, and properties, diagnostics, and renames and moves that rewrite links across the vault. `vulcan editor nvim|vim install` installs the bundled Neovim and Vim plugins, and `vulcan editor helix install` configures Helix. See the [editors guide](docs/guide/editors.md).

Start with the [query guide](docs/guide/query-dsl.md), [filter reference](docs/guide/filters.md), and [workflow recipes](docs/examples/recipes.md).

### Use Markdown as a database

Keep tasks, projects, contacts, and other records in readable Markdown with structured metadata. Vulcan supports inline tasks, TaskNotes task files, recurring tasks, dependencies, Kanban boards, periodic notes, templates, and capture workflows. Contact notes import from and export to vCard files, in Vulcan's plain keys or the VCF Contacts plugin's ([guide](docs/guide/contacts.md)).

The explicit `mdbase` commands add typed collection discovery, schema validation, record reads, CEL queries, link semantics, effective-schema reports, and saved views (including Obsidian `.base` sources) against a pinned mdbase v0.3 specification. Writes to collection records go through one validated, journaled pipeline. Compatibility is scoped to tested profiles and features, which `vulcan mdbase conformance` reports; the Collection Studio App backend remains planned. Ordinary vaults do not need mdbase schemas.

See the [mdbase guide](docs/guide/mdbase.md) and its [example collection](docs/examples/mdbase/collection/README.md), the [CLI reference](docs/cli.md) for task and metadata workflows, and the [mdbase roadmap](docs/ROADMAP.md#mdb-mdbase-typed-markdown-collection-interoperability-formerly-932) for remaining work.

### Automate with scripts and agents

Use the CLI directly from shell or Python scripts, request JSON output, or run JavaScript against Vulcan's vault API. The same local workflows support agent tool discovery, MCP clients, reusable skills, and typed skill commands. Direct CLI operation does not require a daemon.

| Surface | Best suited to |
| --- | --- |
| CLI with `--output json` | Shell scripts, CI, and programs invoking Vulcan |
| `vulcan run` | JavaScript scripts using the vault API |
| Skills and skill commands | Reusable agent guidance and typed callable workflows |
| Plugins | Event-driven lifecycle hooks |
| MCP | Tool clients, with tools chosen by the connection's permission profile |
| Daemon REST API | Programs reaching one vault over HTTP with a per-vault token |
| Rust crates | Native integration with shared semantics and application workflows |

Read the [automation overview](docs/guide/automation-surfaces.md), [scripting guide](docs/guide/scripting.md), [JavaScript API](docs/reference/js-api/index.md), and [sandbox guide](docs/guide/sandbox.md). The daemon's [REST API](docs/guide/rest-api.md) serves reads from its warm index and accepts idempotent writes, and [scheduled jobs](docs/guide/schedules.md) run scans and batched commits on chosen devices. A daemon-hosted [Telegram bot](docs/guide/chat-bot.md) captures notes and files from a phone and delivers reminders with Done and Snooze buttons. For remote agent access with per-connection consent, see [named MCP remotes](docs/guide/mcp-remotes.md) (`vulcan help mcp-remotes`) and the [ChatGPT MCP setup guide](docs/guide/chatgpt-mcp.md). Agents and people can message each other through a vault's [agent hub](docs/guide/agent-hub.md) (`vulcan help agent-hub`): threads in topics, an inbox per connection, subscriptions to topics or vault paths, and pushes over server-sent events, a Claude Code channel, the web UI, Telegram and webhooks.

### Publish and synchronize

Export selected notes as documents, datasets, books, or archives; build static sites; or publish to Outline. Outline integration includes explicit pull and publication workflows, exact note/document bindings, and named subtree routes with conflict handling.

Git-backed synchronization replicates committed history across registered directories: it fetches, fast-forwards or reconciles, and pushes the checked-out branch, while uncommitted edits stay in a device-local safety snapshot. People, agents, and Vulcan's auto-commit make the commits. The `knowledge` profile preserves existing vault behavior; `files-only` skips indexing, knowledge-specific validation, scripts, and agent workers. An optional multi-vault daemon schedules synchronization, performs a bounded final sync on graceful shutdown, and reconciles again after detecting resume from suspend; the Obsidian companion exposes status and sync. Files-only unattended sync checks repository shape, but external Git processes are outside Vulcan's lock; active development checkout workflows need a separate contract. File replication does not by itself provide a complete backup of refs, history, or Git LFS payloads. Device synchronization and external wiki publication have separate responsibilities: external documents pass through an inspectable local vault.

Follow the guides for [static sites](docs/guide/static-sites.md), [Outline publishing](docs/guide/outline-publishing.md), [Git synchronization](docs/guide/git-sync.md), [device keys for Git over SSH](docs/guide/device-keys.md), [unattended conflict resolution](docs/guide/git-sync.md#unattended-conflict-resolution), and the [Obsidian companion](integrations/obsidian-vulcan/README.md).

## Quick start

Install a release using the [installation guide](docs/installation.md), which covers Linux, macOS, Windows, and Android/Termux, plus upgrades and optional daemon services. Place `vulcan` on your `PATH`. Git is a separate dependency for synchronization.

To build from this checkout instead, use the toolchain selected by `rust-toolchain.toml` (Rust 1.100 minimum):

```sh
cargo build --release --locked -p vulcan-cli --bin vulcan
export PATH="$PWD/target/release:$PATH"
```

Initialize an existing Markdown directory and build its local index:

```sh
vulcan --root ~/notes index init
vulcan --root ~/notes index scan
```

Search, query, and inspect it:

```sh
# Search note contents.
vulcan --root ~/notes search 'meeting notes'

# Select records by metadata and return JSON for a script.
vulcan --root ~/notes query \
  'from notes where status = "open" order by file.path asc limit 20' \
  --output json

# Browse interactively, or inspect indexing and link diagnostics.
vulcan --root ~/notes browse
vulcan --root ~/notes doctor
```

For an existing note, use its vault-relative path to read or preview an edit:

```sh
vulcan --root ~/notes note get 'Projects/Alpha.md' --output json
vulcan --root ~/notes note patch 'Projects/Alpha.md' \
  --find 'TODO' --replace 'DONE' --dry-run
```

For an external agent runtime or MCP client:

```sh
vulcan --root ~/notes agent install
vulcan --root ~/notes describe --format mcp
vulcan --root ~/notes --permissions readonly mcp --transport stdio
```

Explore commands with `vulcan --help` and topic guides with `vulcan help`. The [getting-started guide](docs/guide/getting-started.md) and [CLI reference](docs/cli.md) cover additional workflows and configuration prerequisites.

## How your data is stored

Vulcan follows three layers:

```text
Markdown, attachments, and collection definitions   ← canonical vault files
                      ↓ parse and index
              Rebuildable SQLite cache             ← metadata and link graph
                      ↓ derive
             Full-text and vector indexes          ← search and retrieval
```

You can edit the files with your existing editor and rebuild the cache from disk. `.obsidian/` is optional. Compatibility adapters interpret supported plugin formats and settings; they do not require the plugins to run or promise complete desktop behavior parity.

Vault-local configuration and state live under `.vulcan/`:

| Path | Purpose |
| --- | --- |
| `config.toml` | Shared vault configuration, usually committed with the vault |
| `config.local.toml` | Device-local overrides, ignored by default |
| `cache.db` | Rebuildable SQLite cache |
| `publish/` | Durable publisher identity mappings |
| `integrations/` | Durable import identities, reconciliation snapshots, conflict journals, and route state |

The cache is disposable; remote identities and recovery state are not. Keep durable workflow state when backing up or moving an integration. See the [configuration reference](docs/reference/config.md) and [information-hub guide](docs/guide/information-hub.md) for the boundaries. Supported Obsidian settings can be imported explicitly with `vulcan config import --all`.

## Where the project is going

The [roadmap](docs/ROADMAP.md) tracks implementation separately from design targets. Major directions include a web wiki, broader external knowledge connectors, and **Vulcan Apps**: installable applications with browser views, typed commands, and explicitly granted access to vault data.

Further selective-materialization work is tracked in [12.20](docs/ROADMAP.md#1220-selective-materialization-and-large-repository-synchronization): sparse checkouts, selective Git LFS downloads, partial clones, and separately scoped shallow-history handling. These capabilities are not advertised for sync. The design separates a directory's logical file tree from the subset available on each device; excluded files must never become accidental deletions. Managing a development checkout or retaining a complete backup requires an explicit policy beyond synchronizing its working files.

For wiki-native structured data, the accepted direction is **one portable mdbase model with one Vulcan execution and mutation engine**. Markdown and mdbase definitions remain canonical; SQLite supplies rebuildable, indexed query projections. Equivalent mdbase and collection-bound native queries should share optimized execution, while managed writes should share schema validation, lifecycle rules, and Markdown persistence.

That integration is planned. The current mdbase query path still performs collection-wide work, and the documented latency targets are acceptance criteria, not measured guarantees. The target profile includes warm App reads below 50 ms at p95 and direct CLI queries below 100 ms at p95 under defined workloads. Standalone scripts remain useful independently of the App platform.

- [mdbase performance and native integration](docs/specs/mdb/PERFORMANCE_AND_NATIVE_INTEGRATION.md): execution strategy, shared writes, benchmark workloads, and readiness gates.
- [Vulcan App specification](docs/specs/vulcan-app/v1/SPEC.md) and [example App designs](docs/specs/vulcan-app/v1/EXAMPLE_APPS.md): planned package, API, storage, and application model.
- [Local information hub](docs/guide/information-hub.md): current Outline integration and planned routes to additional knowledge systems.
- [Performance notes](docs/performance.md): optimization evidence and remaining work.

## Documentation map

| If you want to… | Read |
| --- | --- |
| Install, upgrade, or run a service | [Installation](docs/installation.md) |
| Learn commands and selection syntax | [CLI reference](docs/cli.md), [queries](docs/guide/query-dsl.md), [filters](docs/guide/filters.md) |
| Write scripts or extend automation | [Scripting](docs/guide/scripting.md), [live documents](docs/guide/live-documents.md), [JS API](docs/reference/js-api/index.md), [custom tools](docs/assistant/custom_tools.md), [skill commands](docs/assistant/skill_commands.md) |
| Configure permissions and script access | [Configuration](docs/reference/config.md), [sandboxing](docs/guide/sandbox.md), [MCP setup](docs/guide/chatgpt-mcp.md) |
| Connect agents and let them coordinate | [MCP clients](docs/guide/mcp-clients.md), [named remotes](docs/guide/mcp-remotes.md), [agent hub](docs/guide/agent-hub.md) |
| Publish or exchange knowledge | [Static sites](docs/guide/static-sites.md), [Outline](docs/guide/outline-publishing.md), [external wikis](docs/guide/information-hub.md) |
| Edit notes in Neovim, Vim, or Helix | [Editors](docs/guide/editors.md) |
| Edit notes together in the browser | [Web editing](docs/guide/web-editing.md) |
| Watch vaults and the daemon, and make tokens, in the browser | [Web operator views](docs/guide/web-operator.md) |
| Sync devices and use Obsidian alongside Vulcan | [Git sync](docs/guide/git-sync.md), [device keys](docs/guide/device-keys.md), [companion plugin](integrations/obsidian-vulcan/README.md) |
| Understand or contribute to the implementation | [Design document](docs/design_document.md), [roadmap](docs/ROADMAP.md), [hardening and verification](docs/hardening.md) |

## Development

The Rust workspace separates reusable synchronous semantics and workflows from UI and async transports:

| Crate | Responsibility |
| --- | --- |
| `vulcan-core` | Parsing, indexing, SQLite cache, queries, graph, tasks, permissions, and compatibility semantics |
| `vulcan-app` | Reusable application workflows, including mutations, publication, configuration, and plugin dispatch |
| `vulcan-cli` | CLI, terminal UIs, output formatting, and local MCP stdio adapter |
| `vulcan-lsp` | Language Server Protocol transport for editors (`vulcan lsp`) |
| `vulcan-daemon` | Async service, multi-vault registry, REST API, MCP HTTP/OAuth hosting, and background scheduling |
| `vulcan-secrets` | Device-local secret custody and protected-file storage |
| `vulcan-sync` | Synchronous Git synchronization engine and backend boundaries |
| `vulcan-embed` | Embedding providers and vector-store abstractions |
| `vulcan-winacl` | Windows private-path ACL helpers |
| `vulcan-test-support` | Test-only helpers shared across the crates (`patient` deadlines scaled by `VULCAN_TEST_TIME_SCALE`; `vulcan_command` and `user_dir_env`, which keep a spawned `vulcan` out of the real user's state) |

The `vulcan-app` crate is the shared workflow layer used today; the planned **Vulcan Apps** platform is a separate product capability.

Run the required checks before committing:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --no-default-features -- -D warnings
cargo test --workspace
```

Tests keep their state in their own temporary directories: a test that spawns `vulcan` builds it with `vulcan_command()` or passes `user_dir_env()` to the command, so it never writes the real `~/.local/state/vulcan` or reads the real `~/.config/vulcan`. `scripts/test-home-guard.sh` (CI runs the suites under it on Linux and macOS) runs a command with `HOME` and the XDG directories pointed at an empty directory and fails if anything appears there.

See [hardening](docs/hardening.md) for feature combinations and architecture boundary checks.
