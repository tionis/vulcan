# Getting Started

Vulcan works against an Obsidian vault or any plain Markdown directory. Start by initializing `.vulcan/` state, then scan the vault into the rebuildable SQLite cache:

```sh
vulcan --root ~/notes index init
vulcan --root ~/notes index scan
```

Core workflows:

- `vulcan search <query>` for content-oriented lookup.
- `vulcan query '<dsl>'` for typed metadata and file filtering; use `vulcan graph ...` for link-graph traversal and analysis.
- `vulcan note get|create|append|patch` for precise note edits.
- `vulcan tasks list|create|complete|reschedule` for inline tasks and TaskNotes workflows.
- `vulcan export ...` for publication output; `markdown`, `json`, `epub`, and `zip` can apply publication transforms without modifying source notes.
- `vulcan export outline-zip ...` and `vulcan publish outline ...` for one-way Outline export and publication.
- `vulcan site build` for static site output from configured site profiles.
- `vulcan sync ...` for finite Git-backed device synchronization, with `vulcan daemon ...` as the optional multi-wiki background supervisor.
- `vulcan self-update ...` for verified updates of manually installed portable binaries, including an optional unattended schedule.
- `vulcan doctor` to surface unresolved and ambiguous links, links to missing headings and block ids, and parser diagnostics, with suggested repairs it never applies.
- `vulcan mcp ...`, `vulcan agent install`, `vulcan describe`, and `vulcan skill ...` for external assistant runtimes, MCP clients, and workflow skills.

Automation conventions:

- Prefer `--output json` for scripts and external harnesses.
- Use `--dry-run` before bulk or destructive mutations.
- Note names may be ambiguous; pass a full relative path when precision matters.
- When you need repeatable public exports, prefer `export profile create` for the profile-wide settings and `export profile rule ...` for the ordered transform rules stored in `.vulcan/config.toml`.
- To connect an MCP client, start with `vulcan help mcp-clients` (Claude Code on this machine, local HTTP, hosted clients). For claude.ai, ChatGPT or another remote MCP client, continue with `vulcan help mcp-remotes`: register a vault, initialize a read-only named remote, and expose its loopback listener through HTTPS. IndieAuth login and separate per-connection consent govern access. See [named MCP remotes](./mcp-remotes.md) for lifecycle and credential recovery. Do not publish a no-auth private vault endpoint.
- For scripts and other local programs, the daemon also serves an HTTP API with per-vault tokens: `vulcan vault token create <wiki>`, then see the [daemon REST API guide](./rest-api.md).

See also: `vulcan help examples`, `vulcan help filters`, `vulcan help query-dsl`, `vulcan help assistant-integration`, `vulcan export --help`, [Git-backed synchronization](./git-sync.md), [device keys for Git over SSH](./device-keys.md), [installation and portable updates](../installation.md), and [ChatGPT MCP setup](./chatgpt-mcp.md).

## Local information hub direction

Today, Vulcan provides publication/export workflows, conflict-aware Outline routes, Git-backed device synchronization, and a multi-wiki sync daemon while keeping Markdown canonical. The roadmap generalizes this into a local hub with two deliberately separate mechanisms:

- device and file-tree sync backends replicate the vault across devices or storage providers;
- external knowledge routes pull selected remote documents into the vault or publish selected local notes through system-specific connectors.

Named Outline routes and exact document-binding commands are implemented under `vulcan integration`. Connector-neutral frontmatter bindings and connectors for other knowledge systems remain planned. See [Local information hub and external knowledge routes](./information-hub.md) for the current boundary, safety rules, and first connector wave.
