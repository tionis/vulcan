use serde::Serialize;
use serde_json::Value;
use std::fmt::{Display, Formatter, Write as _};

use crate::mcp_protocol::{McpMethodError, MCP_RESOURCE_NOT_FOUND};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CliArgDescribe {
    pub id: String,
    pub long: Option<String>,
    pub short: Option<char>,
    pub help: Option<String>,
    pub required: bool,
    pub value_names: Vec<String>,
    pub possible_values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HelpTopicKind {
    Overview,
    Command,
    Concept,
    Guide,
}

impl Display for HelpTopicKind {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Overview => formatter.write_str("overview"),
            Self::Command => formatter.write_str("command"),
            Self::Concept => formatter.write_str("concept"),
            Self::Guide => formatter.write_str("guide"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelpTopicReport {
    pub name: String,
    pub kind: HelpTopicKind,
    pub summary: String,
    pub body: String,
    pub options: Vec<CliArgDescribe>,
    pub subcommands: Vec<String>,
    pub related: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelpSearchReport {
    pub keyword: String,
    pub matches: Vec<HelpSearchMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelpSearchMatch {
    pub name: String,
    pub kind: HelpTopicKind,
    pub summary: String,
}

#[allow(clippy::too_many_lines)]
#[must_use]
pub fn help_overview() -> HelpTopicReport {
    let concept_names = builtin_help_topics()
        .into_iter()
        .map(|topic| topic.name)
        .collect::<Vec<_>>();

    // Grouped command reference. Each tuple is (group_header, [(command, description)]).
    let groups: &[(&str, &[(&str, &str)])] = &[
        (
            "Notes",
            &[
                (
                    "note get",
                    "Open a note, resolve its path, or print frontmatter",
                ),
                ("note set", "Replace a note's content from stdin or a file"),
                (
                    "note create",
                    "Create a new note with an optional template, data template, and frontmatter",
                ),
                ("note append", "Append text to a note or under a heading"),
                (
                    "note patch",
                    "Find-and-replace inside a note with match-count guard",
                ),
                (
                    "note delete",
                    "Delete a note and report inbound links that would break",
                ),
                (
                    "note rename",
                    "Rename a note in place and rewrite inbound links",
                ),
                ("note open", "Open a note in $EDITOR"),
                ("note links", "List outgoing links for a note"),
                ("note backlinks", "List notes that link to a note"),
                (
                    "note diff",
                    "Show a note's changes since git HEAD or a checkpoint",
                ),
                ("inbox", "Append a quick capture entry to the inbox note"),
                (
                    "template",
                    "Create notes from templates or insert templates into existing notes",
                ),
                (
                    "data-template",
                    "Render data templates (the Knap language) over JSON data",
                ),
            ],
        ),
        (
            "Query & Search",
            &[
                (
                    "query",
                    "Run the shared query surface: DSL, Dataview DQL, or `--where` shortcuts",
                ),
                ("search", "Full-text and semantic search across the vault"),
                ("tags", "List indexed tags and counts across matching notes"),
                (
                    "ls",
                    "List notes filtered by tags, properties, or a path prefix",
                ),
                (
                    "properties",
                    "List indexed property keys with usage counts and observed types",
                ),
                ("backlinks", "List notes that link to the given note"),
                ("links", "List outgoing links from the given note"),
            ],
        ),
        (
            "History & Git",
            &[
                (
                    "changes",
                    "Report note/link/property changes since a baseline",
                ),
                (
                    "git",
                    "Git status, log, diff, blame, and commit within the vault",
                ),
            ],
        ),
        (
            "Refactor",
            &[
                (
                    "refactor",
                    "Vault-wide rename, retag, rewrite, and suggest passes",
                ),
                ("move", "Move a note and rewrite inbound links"),
                (
                    "rename-property",
                    "Rename a frontmatter property key across notes",
                ),
            ],
        ),
        (
            "Tasks",
            &[
                ("tasks", "Create, list, complete, and track TaskNotes tasks"),
                ("kanban", "Inspect and move cards on Kanban boards"),
            ],
        ),
        (
            "Periodic Notes",
            &[
                ("today", "Open today's daily note"),
                (
                    "daily",
                    "Open today's daily note; append text, list notes, or export as ICS",
                ),
                (
                    "periodic",
                    "List, gap-check, and open periodic notes of any cadence",
                ),
            ],
        ),
        (
            "Obsidian Plugin Views",
            &[
                ("bases", "Evaluate and interact with .base files"),
                ("dataview", "Evaluate Dataview inline fields and blocks"),
            ],
        ),
        (
            "Graph & Analysis",
            &[
                (
                    "graph",
                    "Shortest paths, hub notes, orphans, and vault analytics",
                ),
                (
                    "suggest",
                    "Surface plain-text mentions that could become links",
                ),
                ("doctor", "Inspect the vault for broken or suspicious state"),
            ],
        ),
        (
            "Index Maintenance",
            &[
                ("index", "Scan, rebuild, repair, watch, and serve the cache"),
                (
                    "vectors",
                    "Embed, cluster, query, and maintain the vector index",
                ),
                ("cache", "Inspect and maintain the SQLite cache"),
                ("repair", "Repair derived indexes and cache structures"),
            ],
        ),
        (
            "Interactive",
            &[
                ("browse", "Open the note browser TUI with live previews"),
                (
                    "edit",
                    "Open a note in $EDITOR and refresh the cache afterwards",
                ),
                ("open", "Open a note in the Obsidian desktop app"),
            ],
        ),
        (
            "Scripting & Tools",
            &[
                (
                    "run",
                    "Execute JavaScript in the Vulcan runtime sandbox; interactive REPL",
                ),
                (
                    "web",
                    "Fetch URLs and run web searches via configured backends",
                ),
                (
                    "render",
                    "Render markdown from a file or stdin with the terminal renderer",
                ),
                (
                    "plugin",
                    "List, enable, disable, and manually run JS lifecycle plugins",
                ),
                ("tool", "List and run exposed skill command tools"),
                (
                    "skill",
                    "List and read bundled or vault-defined assistant skills on demand",
                ),
            ],
        ),
        (
            "Assistant & Protocols",
            &[(
                "mcp",
                "Start a protocol-native MCP server over stdio or Streamable HTTP",
            )],
        ),
        (
            "Automation & Export",
            &[
                (
                    "saved",
                    "List, show, and run persisted query/report definitions",
                ),
                (
                    "automation",
                    "Run saved reports, checks, and repairs for CI workflows",
                ),
                ("export", "Write static export artifacts from the cache"),
                (
                    "site",
                    "Build, diagnose, and preview static websites from vault profiles",
                ),
                (
                    "checkpoint",
                    "Create and list named cache-state checkpoints",
                ),
            ],
        ),
        (
            "Setup & Configuration",
            &[
                ("init", "Initialize .vulcan/ state for a vault"),
                (
                    "config",
                    "Import Obsidian plugin settings into .vulcan/config.toml",
                ),
                (
                    "agent",
                    "Install harness files, print runtime snippets, and import external agent assets",
                ),
                (
                    "trust",
                    "Manage vault trust for startup scripts and plugins",
                ),
                (
                    "self-update",
                    "Check or replace a manually installed portable Vulcan binary",
                ),
            ],
        ),
        (
            "Help & Info",
            &[
                ("status", "Show vault, cache, git, and config overview"),
                (
                    "help",
                    "Browse integrated docs (this page); `help <topic>` for details",
                ),
                (
                    "describe",
                    "Export machine-readable CLI, OpenAI tools, or MCP schemas",
                ),
                ("completions", "Generate shell completion scripts"),
                ("version", "Print the Vulcan version"),
            ],
        ),
    ];

    let mut body = String::from(
        "Vulcan is a headless CLI for Obsidian-style markdown vaults. \
        It indexes your notes into a local SQLite cache and exposes them \
        through DQL queries, full-text search, refactors, and a JavaScript runtime.\n\n\
        **Common workflows:**\n\
        - Query notes: `vulcan query 'FROM notes WHERE status = \"open\"'`\n\
        - Search full-text: `vulcan search \"meeting notes\"`\n\
        - Daily note: `vulcan daily`\n\
        - Create a note: `vulcan note create Projects/new-idea.md`\n\
        - List plugins: `vulcan plugin list`\n\
        - Run JS REPL: `vulcan run`\n\n\
        Run `vulcan help <command>` for details on any command.\n\
        Run `vulcan help --search <keyword>` to search all help topics.\n\
        Concept guides: ",
    );
    body.push_str(&concept_names.join(", "));
    body.push_str(
        "\n\nFor external runtimes and tool integrations, `vulcan describe` exports the full \
CLI schema as `json-schema` and the curated agent tool registry as `openai-tools` or `mcp` definitions.\n\n---\n",
    );

    for (group, commands) in groups {
        let _ = writeln!(body, "\n## {group}\n");
        for (cmd, desc) in *commands {
            let _ = writeln!(body, "- `{cmd}` — {desc}");
        }
    }
    HelpTopicReport {
        name: "help".to_string(),
        kind: HelpTopicKind::Overview,
        summary: "Integrated documentation for commands and core concepts.".to_string(),
        body,
        options: Vec::new(),
        subcommands: Vec::new(),
        related: concept_names,
    }
}

fn static_help_topic(
    name: &str,
    kind: HelpTopicKind,
    summary: &str,
    body: &str,
    related: &[&str],
) -> HelpTopicReport {
    HelpTopicReport {
        name: name.to_string(),
        kind,
        summary: summary.to_string(),
        body: body.trim().to_string(),
        options: Vec::new(),
        subcommands: Vec::new(),
        related: related.iter().map(|item| (*item).to_string()).collect(),
    }
}

#[allow(clippy::too_many_lines)]
#[must_use]
pub fn builtin_help_topics() -> Vec<HelpTopicReport> {
    vec![
        static_help_topic(
            "mcp-clients",
            HelpTopicKind::Guide,
            "Connect MCP clients (Claude Code, claude.ai, ChatGPT): stdio, local HTTP, named remotes, what a connection sees, long calls, troubleshooting.",
            include_str!("../../docs/guide/mcp-clients.md"),
            &["mcp", "mcp-remotes", "chatgpt-mcp", "sandbox"],
        ),
        static_help_topic(
            "mcp-remotes",
            HelpTopicKind::Guide,
            "Named MCP remote setup, consent, multi-vault hosting, credentials, and recovery.",
            include_str!("../../docs/guide/mcp-remotes.md"),
            &["mcp", "chatgpt-mcp", "config", "permissions"],
        ),
        static_help_topic(
            "agent-hub",
            HelpTopicKind::Guide,
            "Agent hub: topics, threads, inbox, subscriptions, files, and how posts are pushed (SSE, Claude Code channel, web UI, Telegram, webhooks).",
            include_str!("../../docs/guide/agent-hub.md"),
            &["hub", "mcp-clients", "mcp-remotes", "permissions", "daemon"],
        ),
        static_help_topic(
            "notifications",
            HelpTopicKind::Guide,
            "Notifications over email and Home Assistant: people and per-kind routes in [notifications], quiet hours, the channels in daemon.toml, which device sends, the outbox, the ingress for other services (notify tokens, Alertmanager), monitoring on /health and /metrics, notify test and status.",
            include_str!("../../docs/guide/notifications.md"),
            &["notify", "daemon", "config", "doctor"],
        ),
        static_help_topic(
            "device-config",
            HelpTopicKind::Guide,
            "Declarative daemon.toml: vaults with source, device profiles, per-vault settings, daemon plan/apply, drift and --prune, managed_by.",
            include_str!("../../docs/guide/device-config.md"),
            &["daemon plan", "daemon apply", "vault", "mcp remote", "config"],
        ),
        static_help_topic(
            "device-keys",
            HelpTopicKind::Guide,
            "Device key for Git over SSH: automatic enrollment on clone/add, forge setup, replacing and revoking keys.",
            include_str!("../../docs/guide/device-keys.md"),
            &["device", "sync", "forge", "vault enroll", "devices"],
        ),
        static_help_topic(
            "assistant-integration",
            HelpTopicKind::Guide,
            "External runtime contract for AGENTS.md, skill discovery, permissions, and wrappers.",
            include_str!("../../docs/assistant/pi_integration.md"),
            &["agent", "skill", "describe", "help"],
        ),
        static_help_topic(
            "chatgpt-mcp",
            HelpTopicKind::Guide,
            "Private ChatGPT Developer Mode MCP setup for daily wiki workflows.",
            include_str!("../../docs/guide/chatgpt-mcp.md"),
            &["mcp", "permissions", "daily", "tasks", "agent"],
        ),
        static_help_topic(
            "getting-started",
            HelpTopicKind::Guide,
            "Quick orientation for the CLI and its main workflows.",
            include_str!("../../docs/guide/getting-started.md"),
            &["query", "search", "note get", "note create"],
        ),
        static_help_topic(
            "examples",
            HelpTopicKind::Guide,
            "Representative command patterns for common vault workflows.",
            include_str!("../../docs/examples/recipes.md"),
            &["filters", "query-dsl", "note get", "refactor"],
        ),
        static_help_topic(
            "filters",
            HelpTopicKind::Concept,
            "Typed `--where` filter grammar shared across query, search, and mutations.",
            include_str!("../../docs/guide/filters.md"),
            &["query", "search", "note update"],
        ),
        static_help_topic(
            "query-dsl",
            HelpTopicKind::Concept,
            "The shared query DSL used by `vulcan query` and related tooling.",
            include_str!("../../docs/guide/query-dsl.md"),
            &["query", "ls", "search"],
        ),
        static_help_topic(
            "mdbase",
            HelpTopicKind::Concept,
            "mdbase collections: typed records, CEL queries, saved views, writes, permissions, and conformance.",
            include_str!("../../docs/guide/mdbase.md"),
            &["mdbase query", "mdbase view", "mdbase schema"],
        ),
        static_help_topic(
            "scripting",
            HelpTopicKind::Concept,
            "JavaScript runtime surfaces, reusable automation patterns, and capability boundaries.",
            include_str!("../../docs/guide/scripting.md"),
            &["sandbox", "js", "js.plugins", "describe"],
        ),
        static_help_topic(
            "templates",
            HelpTopicKind::Concept,
            "Templater-compatible templates: execution model, prompts and --var keys, errors, and supported tp.* and app APIs.",
            include_str!("../../docs/guide/templates.md"),
            &["template", "template preview", "template insert", "scripting"],
        ),
        static_help_topic(
            "skill-commands",
            HelpTopicKind::Concept,
            "Declare executable, schema-validated commands inside skills and expose them through CLI, MCP, describe, and JS.",
            include_str!("../../docs/guide/skill_command.md"),
            &[
                "skill command",
                "commands",
                "scripts",
                "scripts/",
                "mcp",
                "tool",
                "tools",
                "schema",
                "json schema",
                "permissions",
                "sandbox",
                "skill run",
            ],
        ),
        static_help_topic(
            "custom-tools",
            HelpTopicKind::Guide,
            "Author, inspect, lint, test, and expose skill-backed custom tools.",
            include_str!("../../docs/assistant/custom_tools.md"),
            &[
                "tool",
                "tool init",
                "tool lint",
                "tool test",
                "tool compat",
                "tool run",
                "skill commands",
            ],
        ),
        static_help_topic(
            "static-sites",
            HelpTopicKind::Guide,
            "Profile-driven static publishing, diagnostics, and local preview workflow.",
            include_str!("../../docs/guide/static-sites.md"),
            &["site", "render", "note get", "export"],
        ),
        static_help_topic(
            "generated-navigation",
            HelpTopicKind::Guide,
            "Generated folder-note navigation: Waypoint and Landmark regions, planning, reconciliation, moves, exports, and the Waypoint importer.",
            include_str!("../../docs/guide/navigation.md"),
            &["navigation plan", "navigation reconcile", "config import waypoint", "doctor"],
        ),
        static_help_topic(
            "typed-relationships",
            HelpTopicKind::Guide,
            "Typed relationships: the registry, `@type` alias annotations, frontmatter properties, queries, doctor, reconciliation, and the Wikilink Types importer.",
            include_str!("../../docs/guide/relationships.md"),
            &["graph relationships", "refactor relationships reconcile", "config import wikilink-types"],
        ),
        static_help_topic(
            "contact-notes",
            HelpTopicKind::Guide,
            "Contact notes and vCard interchange: native and VCF Contacts keys, import, export, validation, avatars, and contact sources.",
            include_str!("../../docs/guide/contacts.md"),
            &["contact import-vcf", "contact export-vcf", "contact validate", "config import vcf-contacts"],
        ),
        static_help_topic(
            "asset-localization",
            HelpTopicKind::Guide,
            "Asset localization: remote and data images as vault attachments, naming, network limits, credentials, duplicates, orphans, and the Local Images Plus importer.",
            include_str!("../../docs/guide/assets.md"),
            &["assets localize", "assets dedupe", "assets orphans", "config import local-images-plus"],
        ),
        static_help_topic(
            "attachment-extraction",
            HelpTopicKind::Guide,
            "Attachment text extraction: the `[extraction]` command, what it claims, per-file outcomes and doctor codes, re-extraction, hostile files, and embeddings privacy.",
            include_str!("../../docs/guide/attachment-extraction.md"),
            &["scan", "doctor", "search", "artifact import"],
        ),
        static_help_topic(
            "web-archival",
            HelpTopicKind::Guide,
            "Web archival: Wayback Machine and archive.today snapshots for linked URLs, recording policies, profiles, and Wayback Archiver notes.",
            include_str!("../../docs/guide/web-archive.md"),
            &["web archive", "web fetch"],
        ),
        static_help_topic(
            "language-diagnostics",
            HelpTopicKind::Guide,
            "Language diagnostics: LanguageTool checks of note prose, excluded syntax, profiles, dictionaries, applying suggestions, and the LanguageTool importer.",
            include_str!("../../docs/guide/language-check.md"),
            &["lint language", "lint apply", "config import languagetool"],
        ),
        static_help_topic(
            "sandbox",
            HelpTopicKind::Concept,
            "Sandbox guarantees and execution limits for JavaScript-backed features.",
            include_str!("../../docs/guide/sandbox.md"),
            &["scripting", "js.vault", "web"],
        ),
        static_help_topic(
            "js",
            HelpTopicKind::Concept,
            "Overview of the JS runtime surface, including current and planned namespaces.",
            include_str!("../../docs/reference/js-api/index.md"),
            &["js.contract", "js.vault", "js.vault.graph", "js.vault.note"],
        ),
        static_help_topic(
            "js.contract",
            HelpTopicKind::Concept,
            "Versioned contract for Vulcan's JavaScript runtime namespaces.",
            include_str!("../../docs/reference/js-api/contract.md"),
            &["js", "js.vault", "js.tools", "js.skills", "js.host"],
        ),
        static_help_topic(
            "js.vault",
            HelpTopicKind::Concept,
            "Primary JS namespace for vault-oriented reads, queries, and periodic helpers.",
            include_str!("../../docs/reference/js-api/vault.md"),
            &["js", "js.vault.graph", "js.vault.note"],
        ),
        static_help_topic(
            "js.vault.graph",
            HelpTopicKind::Concept,
            "Planned graph traversal and relationship inspection surface for the JS runtime.",
            include_str!("../../docs/reference/js-api/graph.md"),
            &["js.vault", "graph", "graph path"],
        ),
        static_help_topic(
            "js.vault.note",
            HelpTopicKind::Concept,
            "Shape and usage guidance for the planned JS Note object.",
            include_str!("../../docs/reference/js-api/note-object.md"),
            &["js.vault", "note get", "query"],
        ),
        static_help_topic(
            "js.plugins",
            HelpTopicKind::Concept,
            "Lifecycle plugin registration, hook names, payloads, and trust requirements.",
            include_str!("../../docs/reference/js-api/plugins.md"),
            &["plugin", "run", "trust"],
        ),
        static_help_topic(
            "js.tools",
            HelpTopicKind::Concept,
            "Registry-backed skill command tool discovery, invocation, and runtime context.",
            include_str!("../../docs/reference/js-api/tools.md"),
            &["tool", "js.host", "automation-surfaces"],
        ),
        static_help_topic(
            "js.skills",
            HelpTopicKind::Concept,
            "Agent Skills-compatible command discovery and invocation from the JS runtime.",
            include_str!("../../docs/reference/js-api/skills.md"),
            &["skill", "skill-command", "js.tools", "tools.call"],
        ),
        static_help_topic(
            "js.host",
            HelpTopicKind::Concept,
            "Permission-gated host process execution from the JS runtime.",
            include_str!("../../docs/reference/js-api/host.md"),
            &["tool", "js.tools", "sandbox"],
        ),
        static_help_topic(
            "automation-surfaces",
            HelpTopicKind::Concept,
            "How skills, skill command tools, plugins, and `vulcan run` differ.",
            include_str!("../../docs/guide/automation-surfaces.md"),
            &["tool", "plugin", "scripting"],
        ),
        static_help_topic(
            "reports",
            HelpTopicKind::Concept,
            "Saved report definitions and the commands that create, run, and schedule them.",
            "\
# Vulcan Report System

A **saved report** is a persisted query or check stored as a YAML file in `.vulcan/reports/`.
Reports capture the parameters of a `search`, `query`, or `bases` command so they
can be re-run by name without repeating the flags. `saved create notes` is the
shortcut form for a note-property query built from `query --where/--sort`.

## Creating reports

  vulcan saved create search <name> --where <filter>  # full-text search report
  vulcan saved create notes  <name> --where <filter>  # property query report
  vulcan saved create bases  <name> <file>            # Bases view report

## Running reports

  vulcan saved run <name>              # run one report with full export options
  vulcan automation run <name>         # run one or more reports sequentially
  vulcan automation run --all          # run every report in .vulcan/reports
  vulcan automation run <name> --scan  # run reports + scan + health checks (CI)
  vulcan automation list               # list the saved reports automation can run

## Command roles

| Command            | Scan | Doctor | Exit codes | Best for        |
|--------------------|------|--------|------------|-----------------|
| `saved run`        | no   | no     | 0/1        | one-off runs    |
| `automation run`   | opt  | opt    | 0/1/2      | batches + CI    |
| `automation list`  | no   | no     | 0          | discoverability |

## Report file format

Reports are TOML files in `.vulcan/reports/<name>.toml`:

  kind: search
  filters: [\"status = done\"]
  description: completed notes

## Tip

Use `--fail-on-issues` with `automation run` to get exit code 2 when checks
complete but still report problems — useful for CI gates.",
            &["saved", "automation", "query"],
        ),
    ]
}

#[must_use]
pub fn builtin_help_topic(name: &str) -> Option<HelpTopicReport> {
    builtin_help_topics()
        .into_iter()
        .find(|topic| topic.name.eq_ignore_ascii_case(name))
}

/// Complete MCP help resource topics from the shared built-in catalog and
/// command topics supplied by the host without importing its CLI parser.
#[must_use]
pub fn help_completion_candidates(command_topics: &[HelpTopicReport], prefix: &str) -> Vec<String> {
    let mut values = vec!["overview".to_string()];
    values.extend(
        builtin_help_topics()
            .into_iter()
            .chain(command_topics.iter().cloned())
            .map(|topic| topic.name.replace(' ', "/")),
    );
    values.sort();
    values.dedup();
    values.retain(|value| value.starts_with(prefix));
    values
}

/// Resolve a help resource with built-in content shared by all hosts. The host supplies
/// command-specific help from its command catalog without making the app layer depend on Clap.
pub fn read_help_resource(
    uri: &str,
    resolve_command: impl FnOnce(&[String]) -> Result<HelpTopicReport, String>,
) -> Option<Result<Value, McpMethodError>> {
    let topic = uri.strip_prefix("vulcan://help/")?;
    let topic_path = topic.split('/').map(ToOwned::to_owned).collect::<Vec<_>>();
    let report = if topic == "overview" {
        Ok(help_overview())
    } else if let Some(builtin) = builtin_help_topic(&topic_path.join(" ")) {
        Ok(builtin)
    } else {
        resolve_command(&topic_path).map_err(|message| help_resource_not_found(uri, message))
    };
    Some(report.map(|report| {
        serde_json::json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": help_markdown(&report),
            }]
        })
    }))
}

/// A help topic as Markdown. Command topics describe the `vulcan` command
/// line; the note says where the MCP equivalent is described.
fn help_markdown(report: &HelpTopicReport) -> String {
    use std::fmt::Write as _;

    let mut text = format!("# {}\n\n{}\n", report.name, report.summary);
    if matches!(report.kind, HelpTopicKind::Command) {
        text.push_str(
            "\nThis topic documents the `vulcan` command line. Over MCP, use the matching tool; `vulcan://help/tools` lists them with their arguments.\n",
        );
    }
    if !report.body.is_empty() {
        text.push('\n');
        text.push_str(&report.body);
        text.push('\n');
    }
    if !report.related.is_empty() {
        let _ = write!(text, "\nRelated: {}\n", report.related.join(", "));
    }
    text
}

fn help_resource_not_found(uri: &str, message: String) -> McpMethodError {
    McpMethodError::JsonRpc {
        code: MCP_RESOURCE_NOT_FOUND,
        message,
        data: Some(serde_json::json!({ "uri": uri })),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        builtin_help_topic, builtin_help_topics, help_completion_candidates, read_help_resource,
        HelpTopicKind, HelpTopicReport,
    };
    use crate::mcp_protocol::{McpMethodError, MCP_RESOURCE_NOT_FOUND};
    use vulcan_core::QueryAst;

    #[test]
    fn completion_tracks_every_builtin_and_injected_command_topic() {
        let command = HelpTopicReport {
            name: "note get".to_string(),
            kind: HelpTopicKind::Command,
            summary: String::new(),
            body: String::new(),
            options: Vec::new(),
            subcommands: Vec::new(),
            related: Vec::new(),
        };
        let values = help_completion_candidates(&[command], "");
        assert!(values.contains(&"overview".to_string()));
        assert!(values.contains(&"note/get".to_string()));
        for topic in builtin_help_topics() {
            assert!(
                values.contains(&topic.name.replace(' ', "/")),
                "{}",
                topic.name
            );
        }
        assert_eq!(
            help_completion_candidates(&[], "chatgpt"),
            vec!["chatgpt-mcp".to_string()]
        );
    }

    #[test]
    fn named_remote_guide_is_available_as_a_completed_mcp_resource() {
        assert_eq!(
            help_completion_candidates(&[], "mcp-rem"),
            vec!["mcp-remotes".to_string()]
        );
        let resource = read_help_resource("vulcan://help/mcp-remotes", |_| {
            panic!("remote guide should be available without a CLI host")
        })
        .unwrap()
        .unwrap();
        assert_eq!(resource["contents"][0]["mimeType"], "text/markdown");
        assert!(resource["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains(include_str!("../../docs/guide/mcp-remotes.md").trim()));
    }

    /// The OBS capability guides are help topics under native names, so
    /// help search and MCP help resources reach them.
    #[test]
    fn obs_capability_guides_are_help_topics() {
        for (name, heading) in [
            ("generated-navigation", "# Generated navigation"),
            ("typed-relationships", "# Typed relationships"),
            ("contact-notes", "# Contacts"),
            ("asset-localization", "# Asset localization"),
            ("web-archival", "# Web archival"),
            ("language-diagnostics", "# Language diagnostics"),
        ] {
            let topic = builtin_help_topic(name).unwrap_or_else(|| panic!("{name}"));
            assert!(topic.body.starts_with(heading), "{name}");
            assert!(!topic.related.is_empty(), "{name}");
        }
    }

    #[test]
    fn attachment_extraction_guide_is_a_help_topic() {
        let topic = builtin_help_topic("attachment-extraction").expect("topic");
        assert!(topic.body.starts_with("# Attachment text extraction"));
        assert!(topic.body.contains("extraction-timed-out"));
        assert!(topic.body.contains("cache_key"));
        assert!(topic.related.contains(&"doctor".to_string()));
    }

    #[test]
    fn query_help_topics_track_the_native_grammar() {
        let filters = builtin_help_topic("filters").expect("filters topic");
        assert!(filters.body.starts_with("# Typed Filters"));
        assert!(filters.body.contains("`matches_i`"));
        assert!(filters.body.contains("`field != null`"));
        assert!(filters.body.contains("A missing property is `null`"));
        assert!(filters.body.contains("`has_tag`"));

        let mdbase = builtin_help_topic("mdbase").expect("mdbase topic");
        assert!(mdbase.body.starts_with("# mdbase Collections"));
        for command in [
            "`vulcan mdbase view SOURCE VIEW`",
            "`vulcan mdbase schema TYPE...`",
            "/mdbase/changes",
        ] {
            assert!(mdbase.body.contains(command), "{command}");
        }

        let dsl = builtin_help_topic("query-dsl").expect("query-dsl topic");
        assert!(dsl.body.starts_with("# Native Query DSL"));
        assert!(dsl.body.contains("from notes"));
        assert!(dsl.body.contains("order by"));
        assert!(dsl
            .body
            .contains("`notes` is currently the only native source"));
        assert!(dsl.body.contains("`from #project`"));

        for example in [
            "from notes where status = active and due <= 2026-04-01",
            "from notes where status = active select file.path, owner, due",
            "from notes order by file.path asc limit 25 offset 50",
            "from notes where status != done and file.tags has_tag project",
        ] {
            QueryAst::from_dsl(example)
                .unwrap_or_else(|error| panic!("documented query {example:?} failed: {error}"));
        }
    }

    #[test]
    fn runtime_help_topics_document_capability_intersections() {
        let sandbox = builtin_help_topic("sandbox").expect("sandbox topic");
        assert!(sandbox
            .body
            .starts_with("# JavaScript Sandbox and Permissions"));
        assert!(sandbox.body.contains("requires `--sandbox none`"));
        assert!(sandbox.body.contains("explicit `execute` permission"));
        assert!(sandbox.body.contains("Projected skill command tools"));

        let scripting = builtin_help_topic("scripting").expect("scripting topic");
        assert!(scripting.body.starts_with("# JavaScript Scripting"));
        assert!(scripting.body.contains("JavaScript plugins"));
        assert!(scripting.body.contains("`host.exec()`"));
        assert!(scripting.body.contains("`[js_runtime]`"));
    }

    #[test]
    fn templates_help_topic_documents_prompt_keys_and_error_codes() {
        let templates = builtin_help_topic("templates").expect("templates topic");
        assert!(templates.body.starts_with("# Templates"));
        assert!(templates.body.contains("`template_input_required`"));
        assert!(templates.body.contains("`suggester_1`"));
        assert!(templates.body.contains("vulcan template show NAME"));
    }

    #[test]
    fn help_resources_use_shared_catalog_and_injected_command_fallback() {
        let overview = read_help_resource("vulcan://help/overview", |_| {
            panic!("built-in overview should not ask the host")
        })
        .unwrap()
        .unwrap();
        assert_eq!(overview["contents"][0]["mimeType"], "text/markdown");
        assert!(overview["contents"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("# "));
        let query = read_help_resource("vulcan://help/query-dsl", |_| {
            panic!("built-in topic should not ask the host")
        })
        .unwrap()
        .unwrap();
        assert!(query["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Native Query DSL"));
        let command = read_help_resource("vulcan://help/note/get", |path| {
            assert_eq!(path, ["note", "get"]);
            Ok(super::HelpTopicReport {
                name: "note get".to_string(),
                kind: super::HelpTopicKind::Command,
                summary: "Read a note".to_string(),
                body: String::new(),
                options: Vec::new(),
                subcommands: Vec::new(),
                related: Vec::new(),
            })
        })
        .unwrap()
        .unwrap();
        let command_text = command["contents"][0]["text"].as_str().unwrap();
        assert!(command_text.contains("note get"));
        assert!(command_text.contains("`vulcan://help/tools`"));
        let missing = read_help_resource("vulcan://help/no-such-topic", |_| {
            Err("unknown help topic".to_string())
        })
        .unwrap()
        .unwrap_err();
        assert!(matches!(
            missing,
            McpMethodError::JsonRpc {
                code: MCP_RESOURCE_NOT_FOUND,
                ..
            }
        ));
        assert!(read_help_resource("vulcan://assistant/config", |_| unreachable!()).is_none());
    }
}
