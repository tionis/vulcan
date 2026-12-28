//! Shared MCP tool catalog and permission-filtered discovery.

#![allow(clippy::must_use_candidate)]

use serde::Serialize;
use serde_json::Value;
use vulcan_core::{ConfigPermissionMode, PermissionMode, PermissionProfile, VaultPaths};

use crate::mcp_protocol::McpMethodError;
use crate::mcp_schemas::{
    changeset_begin_input_schema, changeset_id_input_schema, changeset_land_input_schema,
    changeset_list_input_schema, config_get_input_schema, config_get_output_schema,
    config_set_input_schema, config_set_output_schema, daily_input_schema, daily_output_schema,
    empty_object_schema, git_blame_input_schema, git_commit_input_schema, git_diff_input_schema,
    git_log_input_schema, git_status_input_schema, graph_bindings_input_schema,
    graph_communities_input_schema, graph_relationships_input_schema,
    graph_relationships_output_schema, index_scan_input_schema, index_scan_output_schema,
    link_suggestion_resolve_input_schema, link_suggestions_input_schema, note_append_input_schema,
    note_append_output_schema, note_create_input_schema, note_create_output_schema,
    note_delete_input_schema, note_delete_output_schema, note_get_input_schema,
    note_get_output_schema, note_info_input_schema, note_info_output_schema,
    note_move_input_schema, note_outline_input_schema, note_outline_output_schema,
    note_patch_input_schema, note_patch_output_schema, note_set_input_schema,
    note_set_output_schema, query_input_schema, search_input_schema, search_output_schema,
    status_output_schema, sync_conflicts_input_schema, sync_doctor_input_schema,
    sync_status_input_schema, task_complete_input_schema, task_create_input_schema,
    task_log_input_schema, task_query_input_schema, task_reminder_add_input_schema,
    task_reminder_remove_input_schema, task_reschedule_input_schema, task_set_input_schema,
    wb_check_input_schema, wb_check_output_schema, wb_explain_input_schema,
    wb_explain_output_schema, web_fetch_input_schema, web_fetch_output_schema,
    web_search_input_schema, web_search_output_schema,
};
use crate::mcp_schemas::{
    empty_input_schema, file_get_input_schema, file_put_input_schema, operation_get_input_schema,
};
use crate::mcp_schemas::{
    link_titles_input_schema, link_titles_output_schema, lint_apply_input_schema,
    lint_apply_output_schema, lint_language_input_schema, lint_language_output_schema,
    relationships_reconcile_input_schema, relationships_reconcile_output_schema,
};

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct McpToolAnnotations {
    #[serde(rename = "readOnlyHint")]
    pub read_only_hint: bool,
    #[serde(rename = "destructiveHint")]
    pub destructive_hint: bool,
    #[serde(rename = "idempotentHint")]
    pub idempotent_hint: bool,
    #[serde(rename = "openWorldHint")]
    pub open_world_hint: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpToolId {
    NoteGet,
    NoteOutline,
    Search,
    Query,
    Status,
    Daily,
    TaskQuery,
    TaskCreate,
    TaskSet,
    TaskComplete,
    TaskReschedule,
    TaskLog,
    TaskReminderAdd,
    TaskReminderRemove,
    NoteCreate,
    NoteAppend,
    NotePatch,
    NoteInfo,
    NoteSet,
    NoteDelete,
    WebSearch,
    WebFetch,
    ConfigGet,
    ConfigSet,
    IndexScan,
    GraphCommunities,
    GraphBindings,
    GraphRelationships,
    RelationshipsReconcile,
    LintLanguage,
    LintApply,
    LinkTitles,
    LinkSuggestions,
    LinkSuggestionResolve,
    WbCheck,
    WbExplain,
    SyncStatus,
    SyncDoctor,
    SyncConflicts,
    SyncRefresh,
    SyncResume,
    FileGet,
    FilePut,
    NoteMove,
    GitStatus,
    GitDiff,
    GitLog,
    GitBlame,
    GitCommit,
    ChangesetBegin,
    ChangesetList,
    ChangesetLand,
    ChangesetAbandon,
    OperationGet,
    CalendarAgenda,
    CalendarFree,
    CalendarTasks,
    EventShow,
    ContactSearch,
    ContactShow,
    MeetingNoteCreate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpVisibilityRequirement {
    None,
    Read,
    Write,
    Network,
    /// [`Self::Network`] plus write access to notes.
    NetworkAndWrite,
    Index,
    ConfigRead,
    ConfigWrite,
    GitReadAll,
    /// Git access with full-vault read and write: a commit takes every change.
    GitCommit,
    Refactor,
    /// A `sources.read` scope naming at least one calendar or contact source.
    SourcesRead,
    /// [`Self::SourcesRead`] plus write access to notes.
    SourcesReadAndWrite,
}

#[derive(Debug, Clone, Copy)]
pub struct McpToolCatalogEntry {
    pub id: McpToolId,
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub visibility: McpVisibilityRequirement,
    /// Also needs the profile's `destructive` permission (overwrite or delete).
    pub destructive: bool,
    pub annotations: McpToolAnnotations,
    pub input_schema: fn() -> Value,
    pub output_schema: Option<fn() -> Value>,
    pub examples: &'static [&'static str],
}

#[allow(clippy::fn_params_excessive_bools)]
const fn mcp_annotations(
    read_only_hint: bool,
    destructive_hint: bool,
    idempotent_hint: bool,
    open_world_hint: bool,
) -> McpToolAnnotations {
    McpToolAnnotations {
        read_only_hint,
        destructive_hint,
        idempotent_hint,
        open_world_hint,
    }
}

pub const MCP_TOOL_CATALOG: &[McpToolCatalogEntry] = &[
    McpToolCatalogEntry {
        id: McpToolId::NoteGet,
        name: "note_get",
        title: "Read Note Content",
        description: "Read one note or markdown file, optionally selecting a section, heading, block, or line range.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: note_get_input_schema,
        output_schema: Some(note_get_output_schema),
        examples: &[
            "vulcan note get Projects/Alpha --section status@12",
            "vulcan note get Dashboard --mode html",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteOutline,
        name: "note_outline",
        title: "Inspect Note Outline",
        description: "Inspect a note's semantic sections and block references for scoped follow-up reads and patches.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: note_outline_input_schema,
        output_schema: Some(note_outline_output_schema),
        examples: &[
            "vulcan note outline Dashboard",
            "vulcan note outline Dashboard --section dashboard/tasks@9 --depth 1",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::Search,
        name: "search",
        title: "Search Vault",
        description: "Run full-text or hybrid search across the vault and return structured hits with snippets and section metadata.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: search_input_schema,
        output_schema: Some(search_output_schema),
        examples: &[
            "vulcan search meeting",
            "vulcan search release --tag project --limit 5",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::Query,
        name: "query",
        title: "Query Vault",
        description: "Run the structured Vulcan query surface. Use this for property, tag, path, and DQL-style note queries instead of raw full-text search.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: query_input_schema,
        output_schema: None,
        examples: &[
            "query {\"filters\":[\"status = active\"],\"sort\":\"file.path\"}",
            "query {\"query\":\"TABLE file.link, status WHERE status = \\\"active\\\"\",\"engine\":\"dql\"}",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::Status,
        name: "status",
        title: "Read Vault Status",
        description: "Return a vault overview with note counts, cache size, last scan time, and git status.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: empty_object_schema,
        output_schema: Some(status_output_schema),
        examples: &["vulcan status --output json"],
    },
    McpToolCatalogEntry {
        id: McpToolId::Daily,
        name: "daily",
        title: "Read Daily Notes",
        description: "Read structurally known daily notes. Use operation=latest for the newest existing daily note, operation=today only for today's date, show for a known date, and list/range for windows. Prefer this over search or generic query for journal requests.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: daily_input_schema,
        output_schema: Some(daily_output_schema),
        examples: &["daily {\"operation\":\"latest\",\"include_content\":true}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GraphCommunities,
        name: "graph_communities",
        title: "Inspect Graph Communities",
        description: "Compute note-graph communities, orphan placement hints, and bridge notes.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: graph_communities_input_schema,
        output_schema: None,
        examples: &["vulcan graph communities --output json"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GraphBindings,
        name: "graph_bindings",
        title: "Inspect Binding Edges",
        description: "List typed edges between notes and remote objects (published_to, imported_from, mirrors, references, proxies) from frontmatter bindings and route state, with issue codes such as multiply-bound, conflicting-binding, unbound-remote and stale-binding.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: graph_bindings_input_schema,
        output_schema: None,
        examples: &["graph_bindings {\"edge\":\"published_to\",\"issues\":true}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GraphRelationships,
        name: "graph_relationships",
        title: "Inspect Typed Relationships",
        description: "List typed relationships between notes (the `[relationships]` registry, declared as `@type` link aliases or frontmatter properties), filtered by type, declaring note, target, or origin and optionally grouped by type, source, or target. Only relationships between notes the connection reads are listed.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: graph_relationships_input_schema,
        output_schema: Some(graph_relationships_output_schema),
        examples: &["graph_relationships {\"type\":\"supersedes\",\"group_by\":\"target\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::LinkSuggestions,
        name: "link_suggestions",
        title: "List Link Suggestions",
        description: "List ranked suggestions for links between notes that are not linked yet, optionally for one note or one feedback status.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: link_suggestions_input_schema,
        output_schema: None,
        examples: &["link_suggestions {\"note\":\"Projects/Alpha\",\"limit\":5}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::LinkSuggestionResolve,
        name: "link_suggestion_resolve",
        title: "Accept Or Reject A Link Suggestion",
        description: "Accept or reject one link suggestion by its id from `link_suggestions`.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, true, false),
        input_schema: link_suggestion_resolve_input_schema,
        output_schema: None,
        examples: &["link_suggestion_resolve {\"id\":\"…\",\"action\":\"accept\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::WbCheck,
        name: "wb_check",
        title: "Check Worldbuilding Notes",
        description: "Run the worldbuilding rule layer over a typed-Markdown collection that carries the worldbuilding pack: timelines, calendars, eras, places, relations and SL notes. Returns diagnostics by code, note and item path, paged, filterable by severity and code family.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: wb_check_input_schema,
        output_schema: Some(wb_check_output_schema),
        examples: &["wb_check {\"severity\":\"error\"}", "vulcan wb check pilot/Askia.md"],
    },
    McpToolCatalogEntry {
        id: McpToolId::WbExplain,
        name: "wb_explain",
        title: "Explain A Worldbuilding Answer",
        description: "Answer whether a worldbuilding entity exists, what a field's value is, or where it is at a time, with the sources, competing claims, suggestions and a trace. Applies SL notes, margins, eras, branches and timeline conversions. Answers in the GM's view when the profile can read every GM note, else in the players' view; pass `audience: \"players\"` before telling players anything.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: wb_explain_input_schema,
        output_schema: Some(wb_explain_output_schema),
        examples: &[
            "wb_explain {\"note\":\"Baalthasar\",\"at\":\"500 n. A.\"}",
            "wb_explain {\"note\":\"Baalthasar\",\"op\":\"value\",\"field\":\"status\",\"at\":950,\"audience\":\"players\"}",
            "vulcan wb explain Baalthasar --at \"500 n. A.\"",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskQuery,
        name: "task_query",
        title: "Query Tasks",
        description: "Run a Tasks plugin query source and return shaped task results. Use this when the user gives task-query semantics directly.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: task_query_input_schema,
        output_schema: None,
        examples: &["task_query {\"query\":\"not done\\ndue before tomorrow\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskCreate,
        name: "task_create",
        title: "Create Task",
        description: "Create a task: a TaskNotes note with its whole frontmatter (status, projects, blocked_by, custom fields) in one commit, or an inline checkbox in a note or the inbox. Prefer this over raw note edits for new tasks.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: task_create_input_schema,
        output_schema: None,
        examples: &[
            "task_create {\"text\":\"Call Alex\",\"due\":\"tomorrow\"}",
            "task_create {\"text\":\"Roll out the server package\",\"status\":\"open\",\"projects\":[\"[[Server Package]]\"],\"blocked_by\":[\"[[phoenix-check]]\"],\"fields\":{\"owner\":\"agent\"}}",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskSet,
        name: "task_set",
        title: "Set Task Fields",
        description: "Set one or several fields of a TaskNotes task, custom ones included, in one write and one commit. Values are checked against the vault's task configuration first. Prefer this over patching task frontmatter by hand.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, true, false),
        input_schema: task_set_input_schema,
        output_schema: None,
        examples: &["task_set {\"task\":\"phoenix-check\",\"fields\":{\"status\":\"in-progress\",\"claimedBy\":\"normandy:grimoire\",\"claimedAt\":\"2026-12-15T10:00\"}}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskComplete,
        name: "task_complete",
        title: "Complete Task",
        description: "Mark one resolved task complete using task-aware mutation rules. Prefer this over raw note patching for task completion.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, true, false),
        input_schema: task_complete_input_schema,
        output_schema: None,
        examples: &["task_complete {\"task\":\"Tasks/Call Alex\",\"date\":\"today\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskReschedule,
        name: "task_reschedule",
        title: "Reschedule Task",
        description: "Update a task due date using task-aware mutation rules. Prefer this over raw note patching for due-date changes.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, true, false),
        input_schema: task_reschedule_input_schema,
        output_schema: None,
        examples: &["task_reschedule {\"task\":\"Tasks/Call Alex\",\"due\":\"2026-05-09\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskLog,
        name: "task_log",
        title: "Log to Task",
        description: "Append a dated line to a TaskNotes task's `## Log` section (made when missing), naming the task by its slug (its `id` property, else its file name). With `post: true` the line is also posted to the newest hub thread that references the task. Use it to record progress or a decision on the task itself.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: task_log_input_schema,
        output_schema: None,
        examples: &["task_log {\"task\":\"ship-it\",\"text\":\"Packaged 1.2 for Debian\",\"post\":true}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskReminderAdd,
        name: "task_reminder_add",
        title: "Add Task Reminder",
        description: "Add one reminder to a TaskNotes task. Relative reminders follow the task's due (else scheduled) date, so they move with a recurring task.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: task_reminder_add_input_schema,
        output_schema: None,
        examples: &["task_reminder_add {\"task\":\"Dentist\",\"reminder\":\"-1h\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::TaskReminderRemove,
        name: "task_reminder_remove",
        title: "Remove Task Reminder",
        description: "Remove one reminder from a TaskNotes task by its id.",
        visibility: McpVisibilityRequirement::Write,
        destructive: true,
        annotations: mcp_annotations(false, true, true, false),
        input_schema: task_reminder_remove_input_schema,
        output_schema: None,
        examples: &["task_reminder_remove {\"task\":\"Dentist\",\"id\":\"rem_1793763587775_0\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteCreate,
        name: "note_create",
        title: "Create Note",
        description: "Create a new note from explicit body text, optional template, and optional frontmatter properties.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: note_create_input_schema,
        output_schema: Some(note_create_output_schema),
        examples: &[
            "vulcan note create Inbox/Idea --template daily --frontmatter status=idea",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteAppend,
        name: "note_append",
        title: "Append To Note",
        description: "Append text to a note, prepend it, or insert it below a heading; periodic targets are also supported.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: note_append_input_schema,
        output_schema: Some(note_append_output_schema),
        examples: &[
            "vulcan note append Projects/Alpha \"Shipped\" --after-heading \"## Log\"",
            "vulcan note append \"- Called Alice\" --periodic daily",
        ],
    },
    McpToolCatalogEntry {
        id: McpToolId::NotePatch,
        name: "note_patch",
        title: "Patch Note Text",
        description: "Perform a guarded find-and-replace inside one note or one selected note scope.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: note_patch_input_schema,
        output_schema: Some(note_patch_output_schema),
        examples: &["vulcan note patch Projects/Alpha --find TODO --replace DONE"],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteInfo,
        name: "note_info",
        title: "Read Note Metadata",
        description: "Return summary metadata and graph counts for one resolved note.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: note_info_input_schema,
        output_schema: Some(note_info_output_schema),
        examples: &["vulcan note info Projects/Alpha"],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteSet,
        name: "note_set",
        title: "Replace Note Content",
        description: "Replace one note's body content with supplied text, optionally preserving the existing frontmatter block.",
        visibility: McpVisibilityRequirement::Write,
        destructive: true,
        annotations: mcp_annotations(false, true, true, false),
        input_schema: note_set_input_schema,
        output_schema: Some(note_set_output_schema),
        examples: &["vulcan note set Projects/Alpha --no-frontmatter < body.md"],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteDelete,
        name: "note_delete",
        title: "Delete Note",
        description: "Delete one note and report the backlinks that would become unresolved.",
        visibility: McpVisibilityRequirement::Write,
        destructive: true,
        annotations: mcp_annotations(false, true, false, false),
        input_schema: note_delete_input_schema,
        output_schema: Some(note_delete_output_schema),
        examples: &["vulcan note delete Projects/Alpha --dry-run"],
    },
    McpToolCatalogEntry {
        id: McpToolId::WebSearch,
        name: "web_search",
        title: "Search The Web",
        description: "Query the configured web search backend and return structured result rows.",
        visibility: McpVisibilityRequirement::Network,
        destructive: false,
        annotations: mcp_annotations(true, false, false, true),
        input_schema: web_search_input_schema,
        output_schema: Some(web_search_output_schema),
        examples: &["vulcan web search \"rust async\" --limit 5"],
    },
    McpToolCatalogEntry {
        id: McpToolId::WebFetch,
        name: "web_fetch",
        title: "Fetch URL",
        description: "Fetch one URL as markdown, html, or raw content.",
        visibility: McpVisibilityRequirement::Network,
        destructive: false,
        annotations: mcp_annotations(true, false, false, true),
        input_schema: web_fetch_input_schema,
        output_schema: Some(web_fetch_output_schema),
        examples: &["vulcan web fetch https://example.com/article --mode markdown"],
    },
    McpToolCatalogEntry {
        id: McpToolId::LintLanguage,
        name: "lint_language",
        title: "Check Language",
        description: "Check the prose of the selected notes for spelling, grammar, and style with the vault's configured language checker (a LanguageTool server, `language_check.endpoint`), as `vulcan lint language`. Sends note text to that server, so the profile's network rules must allow it. Returns diagnostics with stable ids and replacements; pass the report to lint_apply to fix accepted ones.",
        visibility: McpVisibilityRequirement::Network,
        destructive: false,
        annotations: mcp_annotations(true, false, true, true),
        input_schema: lint_language_input_schema,
        output_schema: Some(lint_language_output_schema),
        examples: &["lint_language {\"query\":\"from notes where file.tags contains \\\"draft\\\"\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::LintApply,
        name: "lint_apply",
        title: "Apply Language Suggestions",
        description: "Apply accepted suggestions from a lint_language report, as `vulcan lint apply`, without asking the checker again. A note changed since the report, or an edit that no longer matches its text, is rejected rather than applied. Previews by default: pass `dry_run: false` to write.",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: lint_apply_input_schema,
        output_schema: Some(lint_apply_output_schema),
        examples: &["lint_apply {\"report\":{},\"accept\":[{\"id\":\"lt-1a2b\"}]}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::LinkTitles,
        name: "link_titles",
        title: "Title Web Links",
        description: "Give bare URLs and untitled web links in the selected notes the titles of the pages they point to, as `vulcan refactor link-titles` (Auto Link Title's format). Fetches each URL under the profile's network rules; a URL that fails or is refused is reported and its links stay untouched. Previews by default: pass `dry_run: false` to write.",
        visibility: McpVisibilityRequirement::NetworkAndWrite,
        destructive: false,
        annotations: mcp_annotations(false, false, false, true),
        input_schema: link_titles_input_schema,
        output_schema: Some(link_titles_output_schema),
        examples: &["link_titles {\"urls\":[\"https://example.com/\"]}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ConfigGet,
        name: "config_get",
        title: "Read Effective Config",
        description: "Read the effective Vulcan config, optionally narrowed to one section.",
        visibility: McpVisibilityRequirement::ConfigRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: config_get_input_schema,
        output_schema: Some(config_get_output_schema),
        examples: &["vulcan config show periodic.daily"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ConfigSet,
        name: "config_set",
        title: "Set Config Value",
        description: "Write one shared config value to `.vulcan/config.toml` using the same parser and auto-commit behavior as the CLI.",
        visibility: McpVisibilityRequirement::ConfigWrite,
        destructive: true,
        annotations: mcp_annotations(false, true, true, false),
        input_schema: config_set_input_schema,
        output_schema: Some(config_set_output_schema),
        examples: &["vulcan config set periodic.daily.template Templates/Daily"],
    },
    McpToolCatalogEntry {
        id: McpToolId::IndexScan,
        name: "index_scan",
        title: "Scan Vault Index",
        description: "Run an incremental or full vault scan and return the resulting scan summary.",
        visibility: McpVisibilityRequirement::Index,
        destructive: false,
        annotations: mcp_annotations(false, false, true, false),
        input_schema: index_scan_input_schema,
        output_schema: Some(index_scan_output_schema),
        examples: &["vulcan index scan --full"],
    },
    McpToolCatalogEntry {
        id: McpToolId::SyncStatus,
        name: "sync_status",
        title: "Inspect Sync Status",
        description: "Inspect the selected vault's Git sync state and exact remote live ref without capturing, publishing, or applying files.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, true),
        input_schema: sync_status_input_schema,
        output_schema: None,
        examples: &["sync_status {}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::SyncDoctor,
        name: "sync_doctor",
        title: "Diagnose Git Sync",
        description: "Run read-only Git layout, ref, journal, filter, cache, and target-platform synchronization diagnostics.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, true),
        input_schema: sync_doctor_input_schema,
        output_schema: None,
        examples: &["sync_doctor {}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::SyncConflicts,
        name: "sync_conflicts",
        title: "Inspect Preserved Sync Conflicts",
        description: "List unresolved preserved conflicts or inspect one immutable conflict record; this tool never resolves a conflict.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: sync_conflicts_input_schema,
        output_schema: None,
        examples: &["sync_conflicts {}", "sync_conflicts {\"conflict_id\":\"01...\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::FileGet,
        name: "file_get",
        title: "Read Vault File",
        description: "Read a bounded slice of any vault file, such as an attachment, as UTF-8 text or base64, with the whole file's content hash.",
        visibility: McpVisibilityRequirement::Read,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: file_get_input_schema,
        output_schema: None,
        examples: &["file_get {\"path\":\"Attachments/diagram.svg\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::FilePut,
        name: "file_put",
        title: "Write Vault File",
        description: "Create or replace a non-Markdown vault file, such as an attachment, from text or base64 (at most 10 MiB).",
        visibility: McpVisibilityRequirement::Write,
        destructive: false,
        annotations: mcp_annotations(false, true, false, false),
        input_schema: file_put_input_schema,
        output_schema: None,
        examples: &["file_put {\"path\":\"Attachments/plan.txt\",\"content\":\"draft\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::SyncRefresh,
        name: "sync_refresh",
        title: "Synchronize Now",
        description: "Start a synchronization of this registered vault now: through the daemon when it runs, otherwise directly. Returns the queued job or the cycle's report.",
        visibility: McpVisibilityRequirement::GitCommit,
        destructive: false,
        annotations: mcp_annotations(false, false, false, true),
        input_schema: empty_input_schema,
        output_schema: None,
        examples: &["sync_refresh {}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::SyncResume,
        name: "sync_resume",
        title: "Resume Synchronization",
        description: "Clear a paused registration so automatic synchronization runs again, and start a synchronization.",
        visibility: McpVisibilityRequirement::GitCommit,
        destructive: false,
        annotations: mcp_annotations(false, false, true, true),
        input_schema: empty_input_schema,
        output_schema: None,
        examples: &["sync_resume {}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::NoteMove,
        name: "note_move",
        title: "Move Or Rename Note",
        description: "Move or rename one note and rewrite every link and embed that points at it; reports the generated navigation (Waypoint tables of contents) the move makes stale, or reconciles it with `[navigation] on_change = \"reconcile\"`.",
        visibility: McpVisibilityRequirement::Refactor,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: note_move_input_schema,
        output_schema: None,
        examples: &["note_move {\"note\":\"Inbox/Idea\",\"destination\":\"Projects/Idea\",\"dry_run\":true}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::RelationshipsReconcile,
        name: "relationships_reconcile",
        title: "Reconcile Typed Relationships",
        description: "Compare a note's typed relationships declared as `@type` link aliases with those in frontmatter properties and, with a `direction`, add what one form lacks to the other (as `vulcan refactor relationships reconcile`). Only additions are made; disagreements it cannot resolve are reported. Previews by default: pass `dry_run: false` to write.",
        visibility: McpVisibilityRequirement::Refactor,
        destructive: false,
        annotations: mcp_annotations(false, false, true, false),
        input_schema: relationships_reconcile_input_schema,
        output_schema: Some(relationships_reconcile_output_schema),
        examples: &["relationships_reconcile {\"direction\":\"alias-to-frontmatter\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GitStatus,
        name: "git_status",
        title: "Show Uncommitted Changes",
        description: "List staged, unstaged, and untracked vault paths.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: git_status_input_schema,
        output_schema: None,
        examples: &["git_status {}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GitDiff,
        name: "git_diff",
        title: "Show Uncommitted Diff",
        description: "Return the unified diff of uncommitted vault changes, optionally for one path.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: git_diff_input_schema,
        output_schema: None,
        examples: &["git_diff {\"path\":\"Projects/Alpha.md\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GitLog,
        name: "git_log",
        title: "List Recent Commits",
        description: "List the most recent commits that touched the vault.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: git_log_input_schema,
        output_schema: None,
        examples: &["git_log {\"limit\":10}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GitBlame,
        name: "git_blame",
        title: "Blame File Lines",
        description: "Show which commit last changed each line of one vault file.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: git_blame_input_schema,
        output_schema: None,
        examples: &["git_blame {\"path\":\"Home.md\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::GitCommit,
        name: "git_commit",
        title: "Commit Vault Changes",
        description: "Commit named `paths`, every vault change (`all: true`), or everything in a `changeset`, running pre-commit hooks; the commit names the client in Vulcan-MCP-* trailers.",
        visibility: McpVisibilityRequirement::GitCommit,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: git_commit_input_schema,
        output_schema: None,
        examples: &["git_commit {\"message\":\"Plan the release\",\"paths\":[\"Plans/Release.md\"]}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ChangesetBegin,
        name: "changeset_begin",
        title: "Begin A Changeset",
        description: "Start a changeset: a branch and worktree outside the vault, indexed. Pass its `id` as `changeset` to note, file, search, query, task, and git tools to work in it until it lands or is abandoned; other writers, sync, and auto-commit do not see it meanwhile.",
        visibility: McpVisibilityRequirement::GitCommit,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: changeset_begin_input_schema,
        output_schema: None,
        examples: &["changeset_begin {\"title\":\"Restructure the guides\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ChangesetList,
        name: "changeset_list",
        title: "List Changesets",
        description: "List the vault's changesets with their commits ahead and uncommitted paths.",
        visibility: McpVisibilityRequirement::GitReadAll,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: changeset_list_input_schema,
        output_schema: None,
        examples: &["changeset_list {}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ChangesetLand,
        name: "changeset_land",
        title: "Land A Changeset",
        description: "Land a changeset on the vault's branch: commit leftovers with `message`, rebase if the branch moved, fast-forward, re-index, and remove the changeset. A rebase conflict keeps the changeset unchanged and names the paths.",
        visibility: McpVisibilityRequirement::GitCommit,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: changeset_land_input_schema,
        output_schema: None,
        examples: &["changeset_land {\"id\":\"01J…\",\"message\":\"Restructure the guides\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ChangesetAbandon,
        name: "changeset_abandon",
        title: "Abandon A Changeset",
        description: "Delete a changeset, its branch, and its worktree without landing anything.",
        visibility: McpVisibilityRequirement::GitCommit,
        destructive: true,
        annotations: mcp_annotations(false, true, false, false),
        input_schema: changeset_id_input_schema,
        output_schema: None,
        examples: &["changeset_abandon {\"id\":\"01J…\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::OperationGet,
        name: "operation_get",
        title: "Get An Operation",
        description: "Report how a tool call that timed out with an `indeterminate` error ended: running, succeeded with its result, or failed. Check it before repeating the call.",
        visibility: McpVisibilityRequirement::None,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: operation_get_input_schema,
        output_schema: None,
        examples: &["operation_get {\"id\":\"01J…\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::CalendarAgenda,
        name: "calendar_agenda",
        title: "Calendar Agenda",
        description: "List the events of the vault's calendar sources (subscribed webcal or CalDAV calendars) in a time window, in time order with their source. Results come from device-local replicas; check `sources[].refreshed_unix_seconds` before saying what is or is not on the calendar.",
        visibility: McpVisibilityRequirement::SourcesRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: crate::mcp_pim::calendar_agenda_input_schema,
        output_schema: None,
        examples: &["calendar_agenda {\"from\":\"2026-12-01\",\"to\":\"2026-12-08\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::CalendarFree,
        name: "calendar_free",
        title: "Find Free Time",
        description: "Find open slots of at least `minutes` in a time window over the merged agenda of the vault's calendar sources, optionally only between `day_start` and `day_end` each day. Cancelled, transparent and (by default) all-day events do not take up time. Results come from device-local replicas; check `sources[].refreshed_unix_seconds` before promising a slot.",
        visibility: McpVisibilityRequirement::SourcesRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: crate::mcp_pim::calendar_free_input_schema,
        output_schema: None,
        examples: &["calendar_free {\"minutes\":60,\"day_start\":\"09:00\",\"day_end\":\"17:00\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::CalendarTasks,
        name: "calendar_tasks",
        title: "List Task-List Tasks",
        description: "List the tasks (VTODO) of the vault's calendar sources, such as CalDAV task lists shared with phones: summary, status, due and start, priority, categories and parent, once per task (a recurring task as its earliest open instance). `status` is open (default), done or all. These are the server's tasks, not the vault's TaskNotes (use the task tools for those); results come from device-local replicas.",
        visibility: McpVisibilityRequirement::SourcesRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: crate::mcp_pim::calendar_tasks_input_schema,
        output_schema: None,
        examples: &["calendar_tasks {\"source\":\"shopping\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::EventShow,
        name: "event_show",
        title: "Show A Calendar Event",
        description: "Show one event of a calendar source by UID (from `calendar_agenda`): its series master and overrides with times, recurrence, location, organizer, attendees and description.",
        visibility: McpVisibilityRequirement::SourcesRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: crate::mcp_pim::event_show_input_schema,
        output_schema: None,
        examples: &["event_show {\"uid\":\"standup@example.com\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ContactSearch,
        name: "contact_search",
        title: "Search Contacts",
        description: "Find contacts in the vault's contact sources (CardDAV address books) by name, nickname, organization, email, or phone digits.",
        visibility: McpVisibilityRequirement::SourcesRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: crate::mcp_pim::contact_search_input_schema,
        output_schema: None,
        examples: &["contact_search {\"query\":\"kim\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::ContactShow,
        name: "contact_show",
        title: "Show A Contact",
        description: "Show one contact of a contact source by UID (from `contact_search`).",
        visibility: McpVisibilityRequirement::SourcesRead,
        destructive: false,
        annotations: mcp_annotations(true, false, true, false),
        input_schema: crate::mcp_pim::contact_show_input_schema,
        output_schema: None,
        examples: &["contact_show {\"uid\":\"kim\"}"],
    },
    McpToolCatalogEntry {
        id: McpToolId::MeetingNoteCreate,
        name: "meeting_note_create",
        title: "Create A Meeting Note From An Event",
        description: "Create the note for a calendar event (one occurrence of a recurring one) once: it is bound to the event and lists attendees as [[Person]] links where exactly one person note matches. Refuses when the event already has its note.",
        visibility: McpVisibilityRequirement::SourcesReadAndWrite,
        destructive: false,
        annotations: mcp_annotations(false, false, false, false),
        input_schema: crate::mcp_pim::meeting_note_create_input_schema,
        output_schema: None,
        examples: &["meeting_note_create {\"uid\":\"review@example.com\"}"],
    },
];

/// Tools that take an optional `changeset` argument and then run in that
/// changeset's worktree instead of the vault. Custom tools always run on the
/// vault: their arguments are their own.
pub fn accepts_changeset(id: McpToolId) -> bool {
    matches!(
        id,
        McpToolId::NoteGet
            | McpToolId::NoteOutline
            | McpToolId::NoteInfo
            | McpToolId::NoteCreate
            | McpToolId::NoteAppend
            | McpToolId::NotePatch
            | McpToolId::NoteSet
            | McpToolId::NoteDelete
            | McpToolId::NoteMove
            | McpToolId::FileGet
            | McpToolId::FilePut
            | McpToolId::Search
            | McpToolId::Query
            | McpToolId::Daily
            | McpToolId::TaskQuery
            | McpToolId::TaskCreate
            | McpToolId::TaskSet
            | McpToolId::TaskComplete
            | McpToolId::TaskReschedule
            | McpToolId::TaskReminderAdd
            | McpToolId::TaskReminderRemove
            | McpToolId::GitStatus
            | McpToolId::GitDiff
            | McpToolId::GitLog
            | McpToolId::GitBlame
            | McpToolId::GitCommit
    )
}

/// Tools of the admin pack: listed only to profiles with `admin_tools`.
pub fn in_admin_pack(id: McpToolId) -> bool {
    matches!(
        id,
        McpToolId::IndexScan
            | McpToolId::ConfigGet
            | McpToolId::ConfigSet
            | McpToolId::GraphCommunities
            | McpToolId::GraphBindings
            | McpToolId::GraphRelationships
            | McpToolId::LinkSuggestions
            | McpToolId::LinkSuggestionResolve
            | McpToolId::ChangesetBegin
            | McpToolId::ChangesetList
            | McpToolId::ChangesetLand
            | McpToolId::ChangesetAbandon
            | McpToolId::SyncStatus
            | McpToolId::SyncDoctor
            | McpToolId::SyncConflicts
            | McpToolId::SyncRefresh
            | McpToolId::SyncResume
    )
}

/// Whether `profile` may work in changesets: it has the admin pack, which
/// holds the changeset tools, and may commit.
pub fn uses_changesets(profile: &PermissionProfile) -> bool {
    profile.admin_tools && requirement_met(McpVisibilityRequirement::GitCommit, false, profile)
}

/// A built-in tool's input schema as `profile` sees it: with the `changeset`
/// argument where the tool takes one and the profile may use changesets.
pub fn tool_input_schema(tool: &McpToolCatalogEntry, profile: &PermissionProfile) -> Value {
    let schema = (tool.input_schema)();
    if accepts_changeset(tool.id) && uses_changesets(profile) {
        crate::mcp_schemas::with_changeset_argument(schema)
    } else {
        schema
    }
}

/// Tools a client should load up front even when it defers the rest behind
/// tool search (`_meta["anthropic/alwaysLoad"]`): the core navigation reads
/// and the most common edit.
pub const ALWAYS_LOADED_TOOLS: &[&str] =
    &["search", "query", "note_get", "note_outline", "note_append"];

pub fn tool_by_name(name: &str) -> Option<&'static McpToolCatalogEntry> {
    MCP_TOOL_CATALOG.iter().find(|tool| tool.name == name)
}

/// Find a built-in tool and apply the profile gate used for discovery.
/// `None` means the name is not a built-in (it may be a custom tool).
pub fn authorize_builtin_tool_call(
    name: &str,
    profile: &PermissionProfile,
    profile_name: &str,
) -> Result<Option<&'static McpToolCatalogEntry>, McpMethodError> {
    let Some(tool) = tool_by_name(name) else {
        return Ok(None);
    };
    if !tool_visible(tool, profile) {
        let requirement = if in_admin_pack(tool.id)
            && !profile.admin_tools
            && requirement_met(tool.visibility, tool.destructive, profile)
        {
            "the admin tool pack (`admin_tools = true`)"
        } else if tool.destructive
            && tool_visible(
                &McpToolCatalogEntry {
                    destructive: false,
                    ..*tool
                },
                profile,
            )
        {
            "destructive access (overwrite or delete)"
        } else {
            visibility_requirement_name(tool.visibility)
        };
        return Err(McpMethodError::tool(format!(
            "permission denied: tool `{}` requires {requirement} under profile `{profile_name}`",
            tool.name,
        )));
    }
    Ok(Some(tool))
}

fn reads_sources(profile: &PermissionProfile) -> bool {
    match &profile.sources.read {
        vulcan_core::config::SourceScopeConfig::Keyword(keyword) => {
            *keyword == vulcan_core::config::PathPermissionKeyword::All
        }
        vulcan_core::config::SourceScopeConfig::Names(names) => !names.is_empty(),
    }
}

fn visibility_requirement_name(requirement: McpVisibilityRequirement) -> &'static str {
    match requirement {
        McpVisibilityRequirement::None => "no access",
        McpVisibilityRequirement::Read => "read access",
        McpVisibilityRequirement::Write => "write access",
        McpVisibilityRequirement::Network => "network access",
        McpVisibilityRequirement::NetworkAndWrite => "network and write access",
        McpVisibilityRequirement::Index => "index access",
        McpVisibilityRequirement::ConfigRead => "config read access",
        McpVisibilityRequirement::ConfigWrite => "config write access",
        McpVisibilityRequirement::GitReadAll => "Git access and full-vault read access",
        McpVisibilityRequirement::GitCommit => "Git access and full-vault read and write access",
        McpVisibilityRequirement::Refactor => "refactor access",
        McpVisibilityRequirement::SourcesRead => "a calendar or contact source in `sources.read`",
        McpVisibilityRequirement::SourcesReadAndWrite => {
            "a calendar source in `sources.read` and write access"
        }
    }
}

/// The built-in tools a profile may see and call, in catalog order.
/// `operation_get` is not among them: a transport that keeps operation
/// records adds it (see [`transport_tools`]).
pub fn visible_tool_catalog(profile: &PermissionProfile) -> Vec<&'static McpToolCatalogEntry> {
    MCP_TOOL_CATALOG
        .iter()
        .filter(|tool| tool.id != McpToolId::OperationGet && tool_visible(tool, profile))
        .collect()
}

/// Whether this vault offers `tool` at all, apart from the profile: tools
/// for a kind of collection are listed only in such a collection.
#[must_use]
pub fn vault_offers(tool: &McpToolCatalogEntry, paths: &VaultPaths) -> bool {
    match tool.id {
        McpToolId::WbCheck | McpToolId::WbExplain => {
            crate::worldbuilding::is_worldbuilding_vault(paths)
        }
        _ => true,
    }
}

/// The built-in tools a profile may see and call in this vault, in catalog
/// order: [`visible_tool_catalog`] less the tools the vault does not offer.
pub fn visible_tool_catalog_in(
    paths: &VaultPaths,
    profile: &PermissionProfile,
) -> Vec<&'static McpToolCatalogEntry> {
    visible_tool_catalog(profile)
        .into_iter()
        .filter(|tool| vault_offers(tool, paths))
        .collect()
}

/// Names of [`visible_tool_catalog_in`].
pub fn active_tool_names_in(paths: &VaultPaths, profile: &PermissionProfile) -> Vec<String> {
    visible_tool_catalog_in(paths, profile)
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}

/// Tools that exist only where the transport provides them.
pub fn transport_tools(operations: bool) -> Vec<&'static McpToolCatalogEntry> {
    MCP_TOOL_CATALOG
        .iter()
        .filter(|tool| operations && tool.id == McpToolId::OperationGet)
        .collect()
}

pub fn active_tool_names(profile: &PermissionProfile) -> Vec<String> {
    visible_tool_catalog(profile)
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}

/// Whether `profile` grants what `tool` needs, and has the admin pack for
/// its tools; the only gate on listing and calling a built-in tool.
pub fn tool_visible(tool: &McpToolCatalogEntry, profile: &PermissionProfile) -> bool {
    (profile.admin_tools || !in_admin_pack(tool.id))
        && requirement_met(tool.visibility, tool.destructive, profile)
}

/// Whether `profile` grants `requirement` (and `destructive`, when set).
pub fn requirement_met(
    requirement: McpVisibilityRequirement,
    destructive: bool,
    profile: &PermissionProfile,
) -> bool {
    if destructive && !matches!(profile.destructive, PermissionMode::Allow) {
        return false;
    }
    match requirement {
        McpVisibilityRequirement::None => true,
        McpVisibilityRequirement::Read => !profile.read.is_none(),
        McpVisibilityRequirement::Write => !profile.write.is_none(),
        McpVisibilityRequirement::Network => profile.network.is_allowed(),
        McpVisibilityRequirement::NetworkAndWrite => {
            profile.network.is_allowed() && !profile.write.is_none()
        }
        McpVisibilityRequirement::Index => matches!(profile.index, PermissionMode::Allow),
        McpVisibilityRequirement::ConfigRead => {
            !matches!(profile.config, ConfigPermissionMode::None)
        }
        McpVisibilityRequirement::ConfigWrite => {
            matches!(profile.config, ConfigPermissionMode::Write)
        }
        McpVisibilityRequirement::GitReadAll => {
            matches!(profile.git, PermissionMode::Allow) && profile.read.is_all()
        }
        McpVisibilityRequirement::GitCommit => {
            matches!(profile.git, PermissionMode::Allow)
                && profile.read.is_all()
                && profile.write.is_all()
        }
        McpVisibilityRequirement::Refactor => !profile.refactor.is_none(),
        McpVisibilityRequirement::SourcesRead => reads_sources(profile),
        McpVisibilityRequirement::SourcesReadAndWrite => {
            reads_sources(profile) && !profile.write.is_none()
        }
    }
}

/// Fails unless `structured` validates against the output schema built-in
/// tool `name` declares: clients such as the MCP SDKs reject results that
/// do not.
#[cfg(test)]
pub(crate) fn assert_matches_output_schema(name: &str, structured: &Value) {
    let tool = tool_by_name(name).expect("a built-in tool");
    let schema = (tool.output_schema.expect("a declared output schema"))();
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(structured)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "{name} result does not match its output schema: {errors:?}\n{structured:#}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_tools_are_listed_only_to_profiles_with_the_admin_pack() {
        let admin_names = |profile: &PermissionProfile| {
            active_tool_names(profile)
                .into_iter()
                .filter(|name| in_admin_pack(tool_by_name(name).unwrap().id))
                .collect::<Vec<_>>()
        };
        // Built-in profiles without the pack list none of its tools, even
        // where they grant what the tools need.
        for profile in [
            PermissionProfile::readonly(),
            PermissionProfile::writer(),
            PermissionProfile::daily_wiki_agent(),
            PermissionProfile::researcher(),
        ] {
            assert!(admin_names(&profile).is_empty(), "{profile:?}");
            assert!(!uses_changesets(&profile));
        }
        let unrestricted = admin_names(&PermissionProfile::unrestricted());
        assert_eq!(
            unrestricted.len(),
            MCP_TOOL_CATALOG
                .iter()
                .filter(|tool| in_admin_pack(tool.id))
                .count()
        );
        assert!(uses_changesets(&PermissionProfile::unrestricted()));
        // maintainer has the pack, within its permissions.
        let maintainer = admin_names(&PermissionProfile::maintainer());
        assert!(maintainer.contains(&"config_set".to_string()));
        assert!(maintainer.contains(&"changeset_begin".to_string()));

        // Opting in keeps the other gates: readonly with the pack sees the
        // read-side admin tools only.
        let readonly_admin = PermissionProfile {
            admin_tools: true,
            agent: false,
            ..PermissionProfile::readonly()
        };
        assert_eq!(
            admin_names(&readonly_admin),
            [
                "graph_communities",
                "graph_bindings",
                "graph_relationships",
                "link_suggestions",
                "config_get"
            ]
        );

        // Calling a tool of the pack without it is refused, naming the pack.
        let Err(McpMethodError::Tool { message, .. }) =
            authorize_builtin_tool_call("config_get", &PermissionProfile::readonly(), "readonly")
        else {
            panic!("config_get should need the admin pack");
        };
        assert!(message.contains("admin tool pack"), "{message}");
        // Lacking the permission itself names the permission.
        let Err(McpMethodError::Tool { message, .. }) =
            authorize_builtin_tool_call("config_set", &readonly_admin, "readonly-admin")
        else {
            panic!("config_set should need config write access");
        };
        assert!(message.contains("config write access"), "{message}");

        // The `changeset` argument appears only where changesets can be used.
        let note_create = tool_by_name("note_create").unwrap();
        assert!(
            tool_input_schema(note_create, &PermissionProfile::writer())["properties"]
                .get("changeset")
                .is_none()
        );
        assert!(
            tool_input_schema(note_create, &PermissionProfile::maintainer())["properties"]
                .get("changeset")
                .is_some()
        );
    }

    #[test]
    fn wb_tools_are_listed_only_in_worldbuilding_collections() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let profile = PermissionProfile::readonly();
        let listed = |paths: &VaultPaths| {
            let names = active_tool_names_in(paths, &profile);
            let has = |tool: &str| names.iter().any(|name| name == tool);
            assert_eq!(has("wb_check"), has("wb_explain"));
            has("wb_check")
        };
        // The profile alone would show it; the vault does not offer it.
        assert!(active_tool_names(&profile)
            .iter()
            .any(|name| name == "wb_check"));
        assert!(!listed(&paths));
        std::fs::write(dir.path().join("mdbase.yaml"), "spec_version: \"0.3.0\"\n").unwrap();
        assert!(!listed(&paths), "an mdbase collection without the pack");
        std::fs::create_dir_all(dir.path().join("_worldbuilding")).unwrap();
        std::fs::write(dir.path().join("_worldbuilding/pack.yaml"), "version: 1\n").unwrap();
        assert!(listed(&paths));
        // Every other tool is offered everywhere.
        assert_eq!(
            active_tool_names_in(
                &VaultPaths::new(tempfile::tempdir().unwrap().path()),
                &profile
            )
            .len(),
            active_tool_names(&profile).len() - 2
        );
    }

    #[test]
    fn calendar_and_contact_tools_need_a_named_source() {
        use vulcan_core::config::{SourcePermissionConfig, SourceScopeConfig};
        let pim = [
            "calendar_agenda",
            "calendar_free",
            "calendar_tasks",
            "event_show",
            "contact_search",
            "contact_show",
        ];
        let has_all = |profile: &PermissionProfile| {
            let names = active_tool_names(profile);
            pim.iter().all(|tool| names.iter().any(|name| name == tool))
        };
        let has_none = |profile: &PermissionProfile| {
            let names = active_tool_names(profile);
            pim.iter()
                .all(|tool| !names.iter().any(|name| name == tool))
        };
        assert!(has_none(&PermissionProfile::readonly()));
        assert!(has_none(&PermissionProfile::maintainer()));
        assert!(has_all(&PermissionProfile::unrestricted()));
        let named = PermissionProfile {
            sources: SourcePermissionConfig {
                read: SourceScopeConfig::Names(vec!["team".into()]),
                ..SourcePermissionConfig::default()
            },
            ..PermissionProfile::readonly()
        };
        assert!(has_all(&named));
        let visible = |profile: &PermissionProfile| {
            active_tool_names(profile)
                .iter()
                .any(|name| name == "meeting_note_create")
        };
        assert!(!visible(&named), "a read-only profile cannot create notes");
        assert!(visible(&PermissionProfile::unrestricted()));
        assert!(visible(&PermissionProfile {
            sources: SourcePermissionConfig {
                read: SourceScopeConfig::Names(vec!["team".into()]),
                ..SourcePermissionConfig::default()
            },
            ..PermissionProfile::writer()
        }));
        let empty = PermissionProfile {
            sources: SourcePermissionConfig {
                read: SourceScopeConfig::Names(Vec::new()),
                ..SourcePermissionConfig::default()
            },
            ..PermissionProfile::readonly()
        };
        assert!(has_none(&empty));
    }

    #[test]
    fn the_changeset_argument_is_offered_where_changesets_can_be_used() {
        let note_get = tool_by_name("note_get").unwrap();
        let status = tool_by_name("status").unwrap();
        let has = |tool, profile: &PermissionProfile| {
            tool_input_schema(tool, profile)["properties"]
                .get("changeset")
                .is_some()
        };
        let unrestricted = PermissionProfile::unrestricted();
        assert!(has(note_get, &unrestricted));
        assert!(!has(status, &unrestricted));
        // Without Git access there are no changesets to name.
        assert!(!has(note_get, &PermissionProfile::daily_wiki_agent()));
    }

    #[test]
    fn destructive_tools_need_the_destructive_permission() {
        let daily = PermissionProfile::daily_wiki_agent();
        let writer = PermissionProfile::writer();
        for name in ["note_set", "note_delete"] {
            let tool = tool_by_name(name).unwrap();
            assert!(tool.destructive, "{name}");
            assert!(!tool_visible(tool, &daily), "{name}");
            assert!(tool_visible(tool, &writer), "{name}");
        }
        assert!(tool_visible(tool_by_name("note_append").unwrap(), &daily));
        assert!(matches!(
            authorize_builtin_tool_call("note_delete", &daily, "daily-wiki-agent"),
            Err(McpMethodError::Tool { ref message, .. })
                if message.contains("destructive access")
        ));
    }

    #[test]
    fn the_profile_alone_decides_which_builtins_are_listed_and_callable() {
        let readonly = PermissionProfile::readonly();
        let names = active_tool_names(&readonly);
        assert!(names.iter().any(|name| name == "note_get"));
        assert!(names.iter().any(|name| name == "task_query"));
        assert!(!names.iter().any(|name| name == "note_create"));
        assert!(!names.iter().any(|name| name.starts_with("tool_pack")));
        assert!(matches!(
            authorize_builtin_tool_call("custom_name", &readonly, "readonly"),
            Ok(None)
        ));
        assert!(matches!(
            authorize_builtin_tool_call("tool_pack_list", &readonly, "readonly"),
            Ok(None)
        ));
        assert!(matches!(
            authorize_builtin_tool_call("note_create", &readonly, "readonly"),
            Err(McpMethodError::Tool { .. })
        ));
        let unrestricted = PermissionProfile::unrestricted();
        // Everything but the transport's own operation_get.
        assert_eq!(
            visible_tool_catalog(&unrestricted).len() + transport_tools(true).len(),
            MCP_TOOL_CATALOG.len()
        );
        assert!(transport_tools(false).is_empty());
    }
}
