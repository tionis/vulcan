//! Transport-neutral MCP tool schemas shared by CLI and daemon adapters.

#![allow(clippy::must_use_candidate, clippy::needless_pass_by_value)]

use serde_json::{Map, Value};

pub fn schema_string(description: &str) -> Value {
    serde_json::json!({ "type": "string", "description": description })
}

pub fn schema_boolean(description: &str) -> Value {
    serde_json::json!({ "type": "boolean", "description": description })
}

pub fn schema_integer(description: &str) -> Value {
    serde_json::json!({ "type": "integer", "description": description })
}

pub fn schema_string_enum(description: &str, values: &[&str]) -> Value {
    serde_json::json!({
        "type": "string",
        "description": description,
        "enum": values,
    })
}

pub fn schema_array(items: Value, description: &str) -> Value {
    serde_json::json!({
        "type": "array",
        "description": description,
        "items": items,
    })
}

pub fn schema_object(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut props = Map::new();
    for (key, value) in properties {
        props.insert(key.to_string(), value);
    }
    let mut object = Map::new();
    object.insert("type".to_string(), Value::String("object".to_string()));
    object.insert("properties".to_string(), Value::Object(props));
    object.insert("additionalProperties".to_string(), Value::Bool(false));
    if !required.is_empty() {
        object.insert(
            "required".to_string(),
            Value::Array(
                required
                    .iter()
                    .map(|item| Value::String((*item).to_string()))
                    .collect(),
            ),
        );
    }
    Value::Object(object)
}

/// An output schema: the listed fields, with room for the rest of a report.
pub fn output_object(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut schema = schema_object(properties, required);
    schema["additionalProperties"] = Value::Bool(true);
    schema
}

pub fn empty_object_schema() -> Value {
    schema_object(Vec::new(), &[])
}

pub fn generic_report_output_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": true,
    })
}

fn sync_target_properties() -> Vec<(&'static str, Value)> {
    vec![(
        "remote",
        schema_string("Configured Git remote name; defaults to `origin`."),
    )]
}

pub fn sync_status_input_schema() -> Value {
    let mut properties = sync_target_properties();
    properties.push((
        "detail",
        schema_string_enum(
            "`concise` (default): outcome, planned actions, heads, safety. `full`: the whole report.",
            &["concise", "full"],
        ),
    ));
    schema_object(properties, &[])
}

pub fn sync_doctor_input_schema() -> Value {
    let mut properties = sync_target_properties();
    properties.push((
        "platform",
        schema_string_enum(
            "Optional target platform override for immutable-tree diagnostics.",
            &[
                "linux_native",
                "windows_native",
                "other_native",
                "android_shared",
            ],
        ),
    ));
    schema_object(properties, &[])
}

pub fn sync_conflicts_input_schema() -> Value {
    schema_object(
        vec![(
            "conflict_id",
            schema_string("Optional preserved conflict ID; omit to list unresolved conflicts."),
        )],
        &[],
    )
}

pub fn note_get_input_schema() -> Value {
    schema_object(
        vec![
            (
                "note",
                schema_string("Note path or note identifier to read."),
            ),
            (
                "mode",
                schema_string_enum(
                    "Render selected content as markdown or HTML.",
                    &["markdown", "html"],
                ),
            ),
            (
                "section_id",
                schema_string("Semantic section id from `note_outline`."),
            ),
            ("heading", schema_string("Heading text to scope the read.")),
            (
                "block_ref",
                schema_string("Block reference id without the leading `^`."),
            ),
            (
                "lines",
                schema_string("Optional 1-based line range inside the current selection."),
            ),
            (
                "match",
                schema_string("Optional regex used to keep matching lines only."),
            ),
            (
                "context",
                schema_integer("Surrounding line count to include around each match."),
            ),
            (
                "no_frontmatter",
                schema_boolean("Strip leading YAML frontmatter from the output."),
            ),
            (
                "raw",
                schema_boolean(
                    "Return only the selected content without line numbers in human output.",
                ),
            ),
            (
                "evaluate",
                schema_boolean(
                    "In markdown mode, replace Dataview, Tasks, and Bases embeds with their evaluated results. HTML mode always evaluates.",
                ),
            ),
            (
                "dataview_js",
                schema_string_enum(
                    "How evaluation treats dataviewjs blocks: `off` leaves a notice, `static` runs them in the strict sandbox (cache-backed reads only: no files, network, or host commands), `on` uses the configured sandbox tier and needs the vault to be trusted (`vulcan trust`), else it runs as `static`. Defaults to `on` in trusted vaults and `static` elsewhere, or the vault's `dataview.render_dataview_js`.",
                    &["off", "static", "on"],
                ),
            ),
        ],
        &["note"],
    )
}

pub fn note_outline_input_schema() -> Value {
    schema_object(
        vec![
            (
                "note",
                schema_string("Note path or note identifier to outline."),
            ),
            (
                "section_id",
                schema_string("Optional semantic section id to focus the outline."),
            ),
            (
                "depth",
                schema_integer("Optional relative depth limit for descendant sections."),
            ),
        ],
        &["note"],
    )
}

pub fn search_input_schema() -> Value {
    schema_object(
        vec![
            (
                "query",
                schema_string("Search query string or regex literal."),
            ),
            ("tag", schema_string("Optional tag filter.")),
            (
                "path_prefix",
                schema_string("Optional vault-relative path prefix filter."),
            ),
            (
                "has_property",
                schema_string("Optional property-presence filter."),
            ),
            (
                "filters",
                schema_array(
                    schema_string("Typed property filter."),
                    "Additional typed `--where` filters.",
                ),
            ),
            (
                "mode",
                schema_string_enum("Search mode.", &["keyword", "hybrid"]),
            ),
            (
                "sort",
                schema_string_enum(
                    "Search result sort order.",
                    &[
                        "relevance",
                        "path_asc",
                        "path_desc",
                        "modified_newest",
                        "modified_oldest",
                        "created_newest",
                        "created_oldest",
                    ],
                ),
            ),
            (
                "match_case",
                schema_boolean("Treat the query as case-sensitive."),
            ),
            ("limit", schema_integer("Hits per page (default 20, at most 100).")),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
            (
                "detail",
                schema_string_enum("`concise` (default): path, section, heading, snippet. `full`: every hit field, including chunk ids, line spans, and rank.", &["concise", "full"]),
            ),
            (
                "context_size",
                schema_integer("Context line count to include in snippets."),
            ),
            (
                "raw_query",
                schema_boolean("Disable search query rewriting."),
            ),
            ("fuzzy", schema_boolean("Allow fuzzy expansion fallback.")),
            (
                "explain",
                schema_boolean("Include search explanation details per hit."),
            ),
        ],
        &["query"],
    )
}

pub fn query_input_schema() -> Value {
    schema_object(
        vec![
            (
                "query",
                schema_string("Optional Vulcan query DSL or Dataview DQL source."),
            ),
            (
                "json",
                schema_string("Optional JSON-encoded Vulcan QueryAst payload."),
            ),
            (
                "filters",
                schema_array(
                    schema_string("Typed note filter."),
                    "Typed `--where` filters for note-property queries.",
                ),
            ),
            ("sort", schema_string("Optional note field to sort by.")),
            ("desc", schema_boolean("Sort descending.")),
            (
                "engine",
                schema_string_enum("Query parser.", &["auto", "dsl", "dql"]),
            ),
            (
                "path_prefix",
                schema_string("Restrict notes to this vault-relative path prefix."),
            ),
            (
                "filename_pattern",
                schema_string("Glob matched against the filename including extension, for example `????-??-??.md`."),
            ),
            ("limit", schema_integer("Maximum rows to return; defaults to 50 and is capped at 200 unless allow_large_results is true.")),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
            (
                "fields",
                schema_array(schema_string("Projected result field."), "Fields to include in each note row."),
            ),
            ("include_properties", schema_boolean("Include the complete properties object; false by default.")),
            ("allow_large_results", schema_boolean("Explicitly opt in to limits above 200, up to the hard maximum of 1000.")),
        ],
        &[],
    )
}

pub fn daily_input_schema() -> Value {
    schema_object(
        vec![
            (
                "operation",
                schema_string_enum(
                    "Daily-note read operation. `latest` means the newest existing note; `today` never substitutes another date.",
                    &["latest", "today", "show", "list", "range"],
                ),
            ),
            (
                "date",
                schema_string("Date required by `show` (YYYY-MM-DD or a supported date expression)."),
            ),
            (
                "include_content",
                schema_boolean("Include Markdown content for latest/today/show; defaults to true."),
            ),
            ("from", schema_string("First date for list/range. Without `from` the list starts at the oldest note; with only `from` it runs from that date onward.")),
            ("to", schema_string("Last date for list/range; without it the list runs to the newest note. With neither date, list/range covers every daily note, newest first, up to `limit`.")),
            ("week", schema_boolean("Use the current configured week window.")),
            ("month", schema_boolean("Use the current configured month window.")),
            ("limit", schema_integer("Maximum list/range items; defaults to 20 and cannot exceed 200.")),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
            ("order", schema_string_enum("List/range date order.", &["asc", "desc"])),
            ("include_events", schema_boolean("Include full extracted event objects for list/range; false by default.")),
        ],
        &["operation"],
    )
}

pub fn daily_output_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "operation": { "type": "string" },
            "date": { "type": ["string", "null"] },
            "path": { "type": ["string", "null"] },
            "exists": { "type": "boolean" },
            "content": { "type": "string" },
            "reason": { "type": "string" },
            "items": { "type": "array" }
            ,"page": { "type": "object" }
        },
        "required": ["operation"],
        "additionalProperties": true
    })
}

pub fn task_query_input_schema() -> Value {
    schema_object(
        vec![
            (
                "query",
                schema_string(
                    "Tasks plugin query source such as `not done` or `due before tomorrow`, one condition per line. Alone it runs as written; with structured filters it acts as `filter` (they add their conditions, sorting, and grouping, and archived task notes stay out unless `include_archived`). Use `query` or `filter`, not both.",
                ),
            ),
            (
                "limit",
                schema_integer("Tasks per page (default 50, at most 500)."),
            ),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
            (
                "detail",
                schema_string_enum("`concise` (default): path, line, text, status, dates, priority, tags. `full`: every task field.", &["concise", "full"]),
            ),
            (
                "filter",
                schema_string("Tasks query lines, or a Dataview expression over task fields, combined with the structured filters. Archived task notes stay out unless `include_archived`."),
            ),
            (
                "source",
                schema_string_enum(
                    "Task source model.",
                    &["all", "inline", "tasknotes", "file"],
                ),
            ),
            ("status", schema_string("Filter by status.")),
            (
                "priority",
                schema_string(
                    "Filter by priority: a level (`high`), optionally after `above`, `below`, or `not` (`above normal`). Inline tasks rank lowest, low, none (normal), medium, high, highest; TaskNotes tasks rank by the configured priorities, named by value or label. An unknown level is an error naming the valid ones.",
                ),
            ),
            (
                "due_before",
                schema_string("Filter tasks due before this date."),
            ),
            (
                "due_after",
                schema_string("Filter tasks due after this date."),
            ),
            ("project", schema_string("Filter by project.")),
            ("context", schema_string("Filter by context.")),
            (
                "group_by",
                schema_string("Group result rows by task field."),
            ),
            ("sort_by", schema_string("Sort result rows by task field.")),
            (
                "include_archived",
                schema_boolean("Include archived TaskNotes tasks."),
            ),
        ],
        &[],
    )
}

fn task_fields_schema(description: &str) -> Value {
    serde_json::json!({
        "type": "object",
        "description": description,
        "additionalProperties": true,
    })
}

pub fn task_create_input_schema() -> Value {
    schema_object(
        vec![
            (
                "text",
                schema_string("Task text (the TaskNotes title), optionally with NLP date/project/context hints."),
            ),
            (
                "kind",
                schema_string_enum(
                    "`tasknote` (or `file`) makes a TaskNotes note; `inline` adds a checkbox line to `note` or the inbox. Default: `tasknote` when a TaskNotes-only argument is given or `tasks.default_source` is `tasknotes`, else `inline`.",
                    &["tasknote", "file", "inline"],
                ),
            ),
            (
                "note",
                schema_string("Note to add an inline task to (inline only)."),
            ),
            ("due", schema_string("Optional due date.")),
            ("priority", schema_string("Optional priority.")),
            (
                "status",
                schema_string("TaskNotes status, one of the configured values (tasknote only)."),
            ),
            (
                "scheduled",
                schema_string("TaskNotes scheduled date (tasknote only)."),
            ),
            (
                "contexts",
                schema_array(schema_string("Context."), "TaskNotes contexts (tasknote only)."),
            ),
            (
                "projects",
                schema_array(
                    schema_string("Project, usually a wikilink such as `[[Server Package]]`."),
                    "TaskNotes projects (tasknote only).",
                ),
            ),
            (
                "tags",
                schema_array(schema_string("Tag."), "Tags (tasknote only)."),
            ),
            (
                "blocked_by",
                schema_array(
                    schema_string("Blocking task, usually a wikilink such as `[[phoenix-check]]`."),
                    "Tasks this one waits for (tasknote only).",
                ),
            ),
            (
                "fields",
                task_fields_schema(
                    "Further frontmatter fields, custom ones included, as JSON values (`{\"owner\": \"agent\", \"needs\": [\"approval\"]}`); they win over the arguments above (tasknote only).",
                ),
            ),
            (
                "filename",
                schema_string("File name for the new task note in the tasks folder, such as `phoenix-check` (`.md` is added), instead of one made from the title by `tasknotes.filename_format`. No folders or `..`; an existing file is refused (tasknote only)."),
            ),
            (
                "body",
                schema_string("Markdown written below the frontmatter in the same change (tasknote only)."),
            ),            (
                "no_nlp",
                schema_boolean("Use `text` as the title without natural-language parsing (tasknote only)."),
            ),
            (
                "from_thread",
                schema_string("A hub thread id: the new task note becomes that thread's task (tasknote only). You must be the thread's starter or a participant."),
            ),
            (
                "session",
                schema_string("Your hub session label, with `from_thread`."),
            ),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["text"],
    )
}

pub fn task_set_input_schema() -> Value {
    schema_object(
        vec![
            (
                "task",
                schema_string("TaskNotes task path, file name, alias, or title."),
            ),
            (
                "fields",
                task_fields_schema(
                    "Fields to set, written in one change: logical TaskNotes names (`status`, `due`, `scheduled`, `priority`, `projects`, `contexts`, `blockedBy`, ...) or any frontmatter key, mapped to JSON values. `null` removes a field. Statuses and priorities must be configured values, dates must be dates (`tomorrow` resolves), list fields take a list or one value.",
                ),
            ),
            (
                "expected_hash",
                schema_string("`content_hash` from an earlier read (`note_get`, or a previous `task_set`); the write is refused with `stale_content` if the task changed since."),
            ),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["task", "fields"],
    )
}

pub fn task_complete_input_schema() -> Value {
    schema_object(
        vec![
            (
                "task",
                schema_string("Task path, title, or inline task selector."),
            ),
            ("date", schema_string("Completion date.")),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["task"],
    )
}

pub fn task_reschedule_input_schema() -> Value {
    schema_object(
        vec![
            (
                "task",
                schema_string("Task path, title, or inline task selector."),
            ),
            ("due", schema_string("New due date.")),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["task", "due"],
    )
}

pub fn task_log_input_schema() -> Value {
    schema_object(
        vec![
            (
                "task",
                schema_string("The task's slug: its `id` property, else its file name."),
            ),
            (
                "text",
                schema_string("What to log, one line; the date is added."),
            ),
            (
                "post",
                schema_boolean(
                    "Also post the line to the hub thread about the task you started or posted in, if its reference was set by a reader of the note. Otherwise, or when there are several, name one in `thread`.",
                ),
            ),
            (
                "thread",
                schema_string("With `post`: the thread to post to, needed unless exactly one such thread is yours."),
            ),
            (
                "session",
                schema_string("Your hub session label, for the post."),
            ),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["task", "text"],
    )
}

pub fn task_reminder_add_input_schema() -> Value {
    schema_object(
        vec![
            (
                "task",
                schema_string("TaskNotes task path, file name, alias, or title."),
            ),
            (
                "reminder",
                schema_string(
                    "An offset relative to due, else scheduled (-15m, -1h, -2d, -1w, -PT30M), an anchored offset (due-1h, scheduled+0m), or a date-time for an absolute reminder (2026-11-05T14:00).",
                ),
            ),
            ("description", schema_string("Optional reminder text.")),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["task", "reminder"],
    )
}

pub fn task_reminder_remove_input_schema() -> Value {
    schema_object(
        vec![
            (
                "task",
                schema_string("TaskNotes task path, file name, alias, or title."),
            ),
            (
                "id",
                schema_string("Reminder id, as task_list or the task's frontmatter reports it."),
            ),
            ("dry_run", schema_boolean("Preview without writing.")),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["task", "id"],
    )
}

pub fn note_create_input_schema() -> Value {
    schema_object(
        vec![
            ("path", schema_string("Vault-relative note path to create.")),
            (
                "body",
                schema_string("Markdown body to write to the new note."),
            ),
            (
                "template",
                schema_string("Optional named template to render first."),
            ),
            (
                "frontmatter",
                serde_json::json!({
                    "type": "object",
                    "description": "Optional frontmatter properties to merge into the created note.",
                    "additionalProperties": true,
                }),
            ),
            (
                "check",
                schema_boolean("Run non-blocking diagnostics on the resulting note."),
            ),
            (
                "dry_run",
                schema_boolean(
                    "Check the path, permission, and frontmatter without creating the note.",
                ),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["path"],
    )
}

pub fn note_append_input_schema() -> Value {
    schema_object(
        vec![
            (
                "note",
                schema_string("Target note identifier when appending to an existing note."),
            ),
            (
                "text",
                schema_string("Text to append, prepend, or insert under a heading."),
            ),
            (
                "mode",
                schema_string_enum("Append mode.", &["append", "prepend", "after_heading"]),
            ),
            (
                "heading",
                schema_string("Heading used when `mode = after_heading`."),
            ),
            (
                "periodic",
                schema_string_enum(
                    "Periodic note target to create or append to.",
                    &["daily", "weekly", "monthly"],
                ),
            ),
            (
                "date",
                schema_string("Reference date for periodic note resolution."),
            ),
            (
                "vars",
                serde_json::json!({
                    "type": "object",
                    "description": "QuickAdd-style template variables available inside the appended text.",
                    "additionalProperties": { "type": "string" }
                }),
            ),
            (
                "check",
                schema_boolean("Run non-blocking diagnostics on the resulting note."),
            ),
            (
                "dry_run",
                schema_boolean(
                    "Report the resulting note as `content` without writing it or creating a missing periodic note.",
                ),
            ),
            (
                "expected_hash",
                schema_string("`content_hash` from an earlier `note_get`; the write is refused with `stale_content` if the note changed since."),
            ),
            (
                "idempotency_key",
                schema_string("Caller-chosen key for this append; repeating a call with the same key and arguments returns the first result without appending again."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["text"],
    )
}

pub fn note_patch_input_schema() -> Value {
    schema_object(
        vec![
            (
                "note",
                schema_string("Note path or markdown file to patch."),
            ),
            (
                "section_id",
                schema_string("Semantic section id to patch inside."),
            ),
            ("heading", schema_string("Heading text to patch inside.")),
            (
                "block_ref",
                schema_string("Block reference id to patch inside."),
            ),
            (
                "lines",
                schema_string("Optional line range inside the selected scope."),
            ),
            ("find", schema_string("Literal text or regex to find.")),
            ("replace", schema_string("Replacement text.")),
            (
                "all",
                schema_boolean("Replace all matches instead of requiring a single match."),
            ),
            (
                "check",
                schema_boolean("Run non-blocking diagnostics on the resulting note."),
            ),
            (
                "dry_run",
                schema_boolean("Preview the patch without writing the file."),
            ),
            (
                "expected_hash",
                schema_string("`content_hash` from an earlier `note_get`; the write is refused with `stale_content` if the note changed since."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["note", "find", "replace"],
    )
}

pub fn note_info_input_schema() -> Value {
    schema_object(
        vec![("note", schema_string("Note path or note identifier."))],
        &["note"],
    )
}

pub fn note_set_input_schema() -> Value {
    schema_object(
        vec![
            ("note", schema_string("Note identifier to replace.")),
            ("content", schema_string("Replacement markdown content.")),
            (
                "dry_run",
                schema_boolean("Report whether the content would change, without writing."),
            ),
            (
                "preserve_frontmatter",
                schema_boolean("Keep the existing frontmatter block and replace only the body."),
            ),
            (
                "check",
                schema_boolean("Run non-blocking diagnostics on the resulting note."),
            ),
            (
                "expected_hash",
                schema_string("`content_hash` from an earlier `note_get`; the write is refused with `stale_content` if the note changed since."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["note", "content"],
    )
}

pub fn note_delete_input_schema() -> Value {
    schema_object(
        vec![
            ("note", schema_string("Note identifier to delete.")),
            (
                "dry_run",
                schema_boolean("Preview deletion and backlinks without removing the file."),
            ),
            (
                "expected_hash",
                schema_string("`content_hash` from an earlier `note_get`; the write is refused with `stale_content` if the note changed since."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["note"],
    )
}

pub fn web_search_input_schema() -> Value {
    schema_object(
        vec![
            ("query", schema_string("Web search query string.")),
            (
                "backend",
                schema_string_enum(
                    "Optional search backend override.",
                    &[
                        "disabled",
                        "auto",
                        "duckduckgo",
                        "kagi",
                        "exa",
                        "tavily",
                        "brave",
                        "ollama",
                    ],
                ),
            ),
            (
                "limit",
                schema_integer("Maximum number of results to return."),
            ),
        ],
        &["query"],
    )
}

pub fn web_fetch_input_schema() -> Value {
    schema_object(
        vec![
            ("url", schema_string("URL to fetch.")),
            (
                "mode",
                schema_string_enum("Fetch output mode.", &["markdown", "html", "raw"]),
            ),
        ],
        &["url"],
    )
}

pub fn config_get_input_schema() -> Value {
    schema_object(
        vec![(
            "section",
            schema_string("Optional dotted config section to return."),
        )],
        &[],
    )
}

pub fn config_set_input_schema() -> Value {
    schema_object(
        vec![
            ("key", schema_string("Dotted config key to write.")),
            ("value", schema_string("Raw CLI-style config value string.")),
            (
                "dry_run",
                schema_boolean("Preview the config change without writing it."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["key", "value"],
    )
}

pub fn index_scan_input_schema() -> Value {
    schema_object(
        vec![
            (
                "full",
                schema_boolean("Force a full scan instead of incremental reconciliation."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress scan auto-commit behavior."),
            ),
        ],
        &[],
    )
}

pub fn graph_communities_input_schema() -> Value {
    schema_object(
        vec![
            (
                "community",
                schema_integer("Optional community id to focus in client displays."),
            ),
            ("orphans", schema_boolean("Include orphan placement hints.")),
            ("bridges", schema_boolean("Include bridge-note rankings.")),
        ],
        &[],
    )
}

pub fn graph_bindings_input_schema() -> Value {
    schema_object(
        vec![
            (
                "route",
                schema_string("Only edges on this integration route (or Outline publish profile)."),
            ),
            (
                "note",
                schema_string("Only edges of this note (path, filename, or alias)."),
            ),
            (
                "edge",
                serde_json::json!({
                    "type": "string",
                    "enum": ["published_to", "imported_from", "mirrors", "references", "proxies"],
                    "description": "Only edges of this kind."
                }),
            ),
            (
                "origin",
                serde_json::json!({
                    "type": "string",
                    "enum": ["frontmatter", "property", "route_state"],
                    "description": "Only edges from this origin."
                }),
            ),
            (
                "issue",
                schema_string("Only edges with this issue code, such as `multiply-bound`."),
            ),
            ("issues", schema_boolean("Only edges with any issue.")),
        ],
        &[],
    )
}

pub fn graph_relationships_input_schema() -> Value {
    schema_object(
        vec![
            (
                "type",
                schema_string("Only relationships of this registry key, such as `supersedes`."),
            ),
            (
                "note",
                schema_string("Only relationships this note declares (path, filename, or alias)."),
            ),
            (
                "target",
                schema_string("Only relationships to this note (path, filename, or alias)."),
            ),
            (
                "origin",
                schema_string_enum(
                    "Only relationships declared this way: a `@type` alias annotation or a frontmatter property.",
                    &["alias", "frontmatter"],
                ),
            ),
            (
                "group_by",
                schema_string_enum(
                    "Also group the edges by type, source, or target.",
                    &["type", "source", "target"],
                ),
            ),
        ],
        &[],
    )
}

fn relationship_edge_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "source_path": {"type": "string"},
            "type": {"type": "string"},
            "label": {"type": "string"},
            "origin": {"type": "string", "enum": ["alias", "frontmatter"]},
            "raw_text": {"type": "string"},
            "target": {"type": "string"},
            "target_path": {"type": ["string", "null"]},
            "byte_offset": {"type": "integer"}
        },
        "required": ["source_path", "type", "label", "origin", "raw_text", "target", "target_path", "byte_offset"]
    })
}

pub fn graph_relationships_output_schema() -> Value {
    output_object(
        vec![
            (
                "types",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "key": {"type": "string"},
                            "label": {"type": "string"},
                            "description": {"type": "string"},
                            "count": {"type": "integer"}
                        },
                        "required": ["key", "label", "count"]
                    }),
                    "The configured relationship types in registry order, with how many selected edges have each.",
                ),
            ),
            (
                "edges",
                schema_array(
                    relationship_edge_schema(),
                    "The selected relationships among readable notes.",
                ),
            ),
            (
                "group_by",
                schema_string_enum("The grouping asked for.", &["type", "source", "target"]),
            ),
            (
                "groups",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "key": {"type": "string"},
                            "count": {"type": "integer"},
                            "edges": {"type": "array", "items": relationship_edge_schema()}
                        },
                        "required": ["key", "count", "edges"]
                    }),
                    "The edges grouped by `group_by`; absent without it.",
                ),
            ),
        ],
        &["types", "edges"],
    )
}

pub fn relationships_reconcile_input_schema() -> Value {
    schema_object(
        vec![
            (
                "query",
                schema_string("Native note query selecting the notes; every readable note when absent."),
            ),
            (
                "direction",
                schema_string_enum(
                    "Which form to complete: add annotated targets to the frontmatter properties, or annotate existing body links to the targets the properties list. Without it the disagreements are only reported.",
                    &["alias-to-frontmatter", "frontmatter-to-alias"],
                ),
            ),
            (
                "format",
                schema_string_enum(
                    "How written properties are laid out: `native` (a new single link stays a value) or `wikilink-types` (always a list of quoted links). Default `native`.",
                    &["native", "wikilink-types"],
                ),
            ),
            (
                "dry_run",
                schema_boolean("Report the changes without writing them. Default true: pass false to write."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &[],
    )
}

pub fn relationships_reconcile_output_schema() -> Value {
    let typed_target = |extra: Vec<(&str, Value)>, required: &[&str]| {
        let mut properties = serde_json::json!({
            "type": {"type": "string"},
            "target": {"type": "string"}
        });
        for (key, value) in extra {
            properties[key] = value;
        }
        let mut required_fields = vec!["type", "target"];
        required_fields.extend_from_slice(required);
        serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": required_fields
        })
    };
    output_object(
        vec![
            (
                "direction",
                serde_json::json!({
                    "type": ["string", "null"],
                    "enum": ["alias-to-frontmatter", "frontmatter-to-alias", null],
                    "description": "The direction asked for; null when only reporting."
                }),
            ),
            (
                "format",
                schema_string_enum("The property layout.", &["native", "wikilink-types"]),
            ),
            ("dry_run", schema_boolean("Whether nothing was written.")),
            (
                "summary",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "notes": {"type": "integer"},
                        "additions": {"type": "integer"},
                        "conflicts": {"type": "integer"}
                    },
                    "required": ["notes", "additions", "conflicts"]
                }),
            ),
            (
                "notes",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "additions": {"type": "array", "items": typed_target(vec![
                                ("form", serde_json::json!({"type": "string", "enum": ["frontmatter", "alias"]})),
                                ("text", serde_json::json!({"type": "string"})),
                            ], &["form", "text"])},
                            "conflicts": {"type": "array", "items": typed_target(vec![
                                ("code", serde_json::json!({"type": "string"})),
                                ("message", serde_json::json!({"type": "string"})),
                            ], &["code", "message"])}
                        },
                        "required": ["path"]
                    }),
                    "Notes with additions or disagreements.",
                ),
            ),
            (
                "updated",
                schema_array(
                    serde_json::json!({"type": "string"}),
                    "Notes written, or that would be written on a dry run.",
                ),
            ),
        ],
        &["direction", "format", "dry_run", "summary", "notes"],
    )
}

pub fn lint_language_input_schema() -> Value {
    let names =
        |description: &str| schema_array(serde_json::json!({"type": "string"}), description);
    schema_object(
        vec![
            (
                "query",
                schema_string("Native note query selecting the notes; every readable note when absent."),
            ),
            (
                "profile",
                schema_string("A `[language_check.profiles]` entry to check with."),
            ),
            (
                "language",
                schema_string("Language for every note, overriding note properties (`en-US`, `de-DE`, or `auto`)."),
            ),
            ("picky", schema_boolean("Override the picky level.")),
            (
                "disabled_rules",
                names("More checker rules to leave out, on top of the config."),
            ),
            (
                "disabled_categories",
                names("More checker categories to leave out, on top of the config."),
            ),
        ],
        &[],
    )
}

fn language_diagnostic_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "id": {"type": "string", "description": "What lint_apply's `accept` takes."},
            "line": {"type": "integer"},
            "column": {"type": "integer"},
            "start": {"type": "integer"},
            "end": {"type": "integer"},
            "text": {"type": "string"},
            "message": {"type": "string"},
            "short_message": {"type": "string"},
            "rule_id": {"type": "string"},
            "rule_description": {"type": "string"},
            "category_id": {"type": "string"},
            "class": {"type": "string"},
            "language": {"type": "string"},
            "replacements": {"type": "array", "items": {"type": "string"}},
            "fixable": {"type": "boolean"}
        },
        "required": ["id", "line", "column", "start", "end", "text", "message", "rule_id", "category_id", "class", "replacements", "fixable"]
    })
}

pub fn lint_language_output_schema() -> Value {
    output_object(
        vec![
            ("profile", schema_string("The language check profile used.")),
            (
                "endpoint",
                schema_string("The checker asked, without credentials or query."),
            ),
            (
                "summary",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "notes": {"type": "integer"},
                        "checked": {"type": "integer"},
                        "requests": {"type": "integer"},
                        "diagnostics": {"type": "integer"},
                        "fixable": {"type": "integer"},
                        "failed": {"type": "integer"},
                        "skipped": {"type": "integer"}
                    },
                    "required": ["notes", "checked", "requests", "diagnostics", "fixable", "failed", "skipped"]
                }),
            ),
            (
                "files",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "content_hash": {"type": "string"},
                            "languages": {"type": "array", "items": {"type": "string"}},
                            "note_options": {"type": "object"},
                            "diagnostics": {"type": "array", "items": language_diagnostic_schema()}
                        },
                        "required": ["path", "content_hash", "languages", "diagnostics"]
                    }),
                    "Notes with diagnostics, by path. Pass the whole report to lint_apply.",
                ),
            ),
            (
                "failures",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "start_line": {"type": "integer"},
                            "end_line": {"type": "integer"},
                            "kind": {"type": "string"},
                            "message": {"type": "string"},
                            "attempts": {"type": "integer"}
                        },
                        "required": ["path", "start_line", "end_line", "kind", "message", "attempts"]
                    }),
                    "Requests that failed after their retries.",
                ),
            ),
            (
                "skipped",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "reason": {"type": "string", "enum": ["ignored", "oversized", "no_text", "request_budget"]}
                        },
                        "required": ["path", "reason"]
                    }),
                    "Notes not sent to the checker.",
                ),
            ),
            (
                "warnings",
                schema_array(
                    serde_json::json!({"type": "string"}),
                    "Problems that did not stop the run.",
                ),
            ),
        ],
        &["endpoint", "summary", "files", "failures", "skipped"],
    )
}

pub fn lint_apply_input_schema() -> Value {
    schema_object(
        vec![
            (
                "report",
                serde_json::json!({
                    "type": "object",
                    "description": "A lint_language result (or `vulcan --output json lint language` output), unchanged."
                }),
            ),
            (
                "accept",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "id": {"type": "string", "description": "A diagnostic id from the report."},
                            "replacement": {"type": "integer", "minimum": 1, "description": "1-based index into its replacements; the first when absent."}
                        },
                        "required": ["id"],
                        "additionalProperties": false
                    }),
                    "The diagnostics to apply.",
                ),
            ),
            (
                "all",
                schema_boolean("Accept every fixable diagnostic's first replacement."),
            ),
            (
                "dry_run",
                schema_boolean(
                    "Report the edits without writing them. Default true: pass false to write.",
                ),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["report"],
    )
}

pub fn lint_apply_output_schema() -> Value {
    output_object(
        vec![
            ("dry_run", schema_boolean("Whether nothing was written.")),
            (
                "applied",
                schema_integer("Edits applied, or that would be."),
            ),
            (
                "rejected",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "id": {"type": "string"},
                            "line": {"type": "integer"},
                            "reason": {"type": "string", "enum": ["stale", "changed", "missing", "overlap", "not_fixable", "no_replacement"]}
                        },
                        "required": ["path", "id", "line", "reason"]
                    }),
                    "Accepted suggestions that could not apply.",
                ),
            ),
            (
                "files",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "patches": {"type": "array", "items": {
                                "type": "object",
                                "properties": {
                                    "id": {"type": "string"},
                                    "line": {"type": "integer"},
                                    "before": {"type": "string"},
                                    "after": {"type": "string"},
                                    "line_before": {"type": "string"},
                                    "line_after": {"type": "string"}
                                },
                                "required": ["id", "line", "before", "after", "line_before", "line_after"]
                            }}
                        },
                        "required": ["path", "patches"]
                    }),
                    "The edits per note.",
                ),
            ),
            (
                "changed_paths",
                schema_array(
                    serde_json::json!({"type": "string"}),
                    "Notes written, or that would be on a dry run.",
                ),
            ),
        ],
        &["dry_run", "applied", "rejected", "files", "changed_paths"],
    )
}

pub fn link_titles_input_schema() -> Value {
    schema_object(
        vec![
            (
                "query",
                schema_string("Native note query selecting the notes; every readable note when absent."),
            ),
            (
                "overwrite",
                schema_boolean("Replace authored link text too, not only missing titles."),
            ),
            (
                "bare_urls",
                schema_boolean("Title bare URLs; overrides `link_titles.bare_urls`."),
            ),
            (
                "autolinks",
                schema_boolean("Title `<https://...>` autolinks; overrides `link_titles.autolinks`."),
            ),
            (
                "urls",
                schema_array(
                    serde_json::json!({"type": "string"}),
                    "Only links whose URL starts with one of these.",
                ),
            ),
            (
                "dry_run",
                schema_boolean("Fetch the titles and report the rewrites without writing them. Default true: pass false to write."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &[],
    )
}

pub fn link_titles_output_schema() -> Value {
    let title_source = serde_json::json!({
        "type": "string",
        "enum": ["title", "open_graph", "twitter", "file_name"]
    });
    output_object(
        vec![
            ("dry_run", schema_boolean("Whether nothing was written.")),
            (
                "summary",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "notes": {"type": "integer"},
                        "links": {"type": "integer"},
                        "urls": {"type": "integer"},
                        "titled": {"type": "integer"},
                        "failed": {"type": "integer"},
                        "skipped": {"type": "integer"}
                    },
                    "required": ["notes", "links", "urls", "titled", "failed", "skipped"]
                }),
            ),
            (
                "files",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "changes": {"type": "array", "items": {
                                "type": "object",
                                "properties": {
                                    "line": {"type": "integer"},
                                    "kind": {"type": "string", "enum": ["bare_url", "autolink", "empty_label", "url_label"]},
                                    "url": {"type": "string"},
                                    "before": {"type": "string"},
                                    "after": {"type": "string"},
                                    "title_source": title_source
                                },
                                "required": ["line", "kind", "url", "before", "after", "title_source"]
                            }}
                        },
                        "required": ["path", "changes"]
                    }),
                    "The rewrites per note.",
                ),
            ),
            (
                "fetches",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "url": {"type": "string"},
                            "status": {"type": "string", "enum": ["titled", "untitled", "failed"]},
                            "final_url": {"type": "string"},
                            "title": {"type": "string"},
                            "title_source": title_source,
                            "error": {"type": "string"},
                            "attempts": {"type": "integer"},
                            "links": {"type": "integer"}
                        },
                        "required": ["url", "status", "attempts", "links"]
                    }),
                    "Each distinct URL and what fetching it gave; a URL the network rules refuse fails with the reason.",
                ),
            ),
            (
                "skipped",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "line": {"type": "integer"},
                            "url": {"type": "string"},
                            "reason": {"type": "string"}
                        },
                        "required": ["path", "line", "url", "reason"]
                    }),
                    "Links left alone.",
                ),
            ),
            (
                "changed_paths",
                schema_array(
                    serde_json::json!({"type": "string"}),
                    "Notes written, or that would be on a dry run.",
                ),
            ),
        ],
        &["dry_run", "summary", "files", "fetches", "skipped", "changed_paths"],
    )
}

pub fn link_suggestions_input_schema() -> Value {
    schema_object(
        vec![
            (
                "note",
                schema_string("Optional note identifier to scope suggestions."),
            ),
            (
                "min_score",
                serde_json::json!({
                    "type": "number",
                    "description": "Minimum composite score to include."
                }),
            ),
            (
                "limit",
                schema_integer("Maximum number of suggestions to return."),
            ),
            (
                "status",
                schema_string_enum(
                    "Feedback status filter.",
                    &["pending", "accepted", "rejected"],
                ),
            ),
        ],
        &[],
    )
}

pub fn wb_check_input_schema() -> Value {
    schema_object(
        vec![
            (
                "path",
                schema_string("Collection-relative note to check alone; omit to check every readable note."),
            ),
            (
                "severity",
                schema_string_enum("Return only diagnostics of this severity.", &["error", "warning"]),
            ),
            (
                "code",
                schema_string("Return only this diagnostic code, or a family such as `time` for every `time.*` code."),
            ),
            (
                "limit",
                schema_integer("Diagnostics per page (default 100, at most 500)."),
            ),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
        ],
        &[],
    )
}

pub fn wb_explain_input_schema() -> Value {
    schema_object(
        vec![
            (
                "note",
                schema_string("Collection-relative path (`.md` optional) or name of the note; an SL note stands for its subject."),
            ),
            (
                "at",
                serde_json::json!({
                    "description": "The time asked about: text in the timeline's notation (`\"500 n. A.\"`), a number on its axis, or a time value object such as `{\"kind\": \"exact\", \"t\": 500}`.",
                    "type": ["string", "number", "object"]
                }),
            ),
            (
                "op",
                schema_string_enum(
                    "The question (default `exists`); `shape` answers the outlines in `frame`.",
                    &["exists", "value", "position", "shape"],
                ),
            ),
            (
                "field",
                schema_string("The field `value` reads (default `status`)."),
            ),
            ("branch", schema_string("Answer on this branch of the timeline.")),
            (
                "audience",
                schema_string_enum(
                    "Whose view: `players` leaves out SL notes and GM-only correlations. Omitted, the GM's view when the profile can read every GM note, else the players'. `gm` is refused when it cannot.",
                    &["gm", "players"],
                ),
            ),
            (
                "canon_floor",
                schema_string_enum(
                    "Ignore notes below this canon (default `personal` for the GM, `idea` for players).",
                    &["idea", "personal", "table"],
                ),
            ),
            (
                "frame",
                schema_string("The frame or map a `shape` question asks about, a note name."),
            ),
            (
                "prepared",
                schema_boolean(
                    "Answer for a prepared or triggered subject's plan (`gm_status` prepared or triggered) instead of hiding it; ignored in the players' view.",
                ),
            ),
        ],
        &["note", "at"],
    )
}

pub fn wb_explain_output_schema() -> Value {
    output_object(
        vec![
            (
                "path",
                schema_string("The subject's collection-relative path."),
            ),
            (
                "sls",
                schema_array(
                    serde_json::json!({"type": "string"}),
                    "The readable SL notes about the subject.",
                ),
            ),
            (
                "timeline",
                serde_json::json!({"type": ["string", "null"], "description": "The subject's timeline; null for the implicit one."}),
            ),
            (
                "query",
                serde_json::json!({"type": "object", "description": "The question as asked: op, at, field, branch."}),
            ),
            (
                "view",
                serde_json::json!({"type": "object", "description": "The view that answered: audience and canon floor."}),
            ),
            (
                "result",
                serde_json::json!({"type": "object", "description": "`answer`, `sources`, `claims`, `suggestions`, `warnings` and `trace`."}),
            ),
        ],
        &["path", "sls", "query", "view", "result"],
    )
}

pub fn wb_check_output_schema() -> Value {
    output_object(
        vec![
            (
                "valid",
                serde_json::json!({"type": "boolean", "description": "No diagnostic of severity `error`."}),
            ),
            ("pack", schema_string("The worldbuilding pack version.")),
            ("notes", schema_integer("Model notes checked.")),
            (
                "errors",
                schema_integer("Errors among all diagnostics, before filtering."),
            ),
            (
                "warnings",
                schema_integer("Warnings among all diagnostics, before filtering."),
            ),
            (
                "diagnostics",
                schema_array(
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "code": {"type": "string"},
                            "severity": {"type": "string", "enum": ["error", "warning"]},
                            "path": {"type": "string"},
                            "at": {"type": "string"},
                            "label": {"type": "string"},
                            "message": {"type": "string"},
                            "related_paths": {"type": "array", "items": {"type": "string"}}
                        },
                        "required": ["code", "severity", "path", "message"]
                    }),
                    "One page of the diagnostics that match `severity` and `code`.",
                ),
            ),
            ("page", serde_json::json!({"type": "object"})),
        ],
        &[
            "valid",
            "pack",
            "notes",
            "errors",
            "warnings",
            "diagnostics",
            "page",
        ],
    )
}

pub fn link_suggestion_resolve_input_schema() -> Value {
    schema_object(
        vec![
            (
                "id",
                schema_string("Suggestion id from `link_suggestions`."),
            ),
            (
                "action",
                schema_string_enum("Accept or reject the suggestion.", &["accept", "reject"]),
            ),
        ],
        &["id", "action"],
    )
}

pub fn note_get_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Resolved path that was read.")),
            ("content", schema_string("Rendered selected content.")),
            (
                "content_hash",
                schema_string("Hash of the whole note as read; pass it as `expected_hash` to guard a later write."),
            ),
            (
                "frontmatter",
                serde_json::json!({ "description": "Parsed frontmatter object when present." }),
            ),
            ("metadata", generic_report_output_schema()),
        ],
        &["path", "content", "content_hash", "metadata"],
    )
}

pub fn note_outline_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Vault-relative note path.")),
            (
                "sections",
                schema_array(
                    generic_report_output_schema(),
                    "Sections with ids, levels, headings, and line spans.",
                ),
            ),
            ("total_lines", schema_integer("Lines in the note.")),
        ],
        &["path", "sections"],
    )
}

/// One search hit, as `vulcan search --output json`, the MCP `search` tool,
/// and the daemon's `/{id}/search` report it.
pub fn search_hit_output_schema() -> Value {
    output_object(
        vec![
            ("document_path", schema_string("Vault-relative path of the document hit.")),
            (
                "document_type",
                schema_string_enum(
                    "The kind of document, by its name as `type:` decides: `canvas` for `.canvas` files, `excalidraw` for `.excalidraw` files and `.excalidraw.md` notes, `note` otherwise. The concise MCP form leaves out `note`.",
                    &["note", "canvas", "excalidraw"],
                ),
            ),
            ("chunk_id", schema_string("Indexed chunk the hit is in.")),
            (
                "heading_path",
                schema_array(
                    serde_json::json!({ "type": "string" }),
                    "Headings above the chunk (a canvas's file name and group, a drawing's file name and frame).",
                ),
            ),
            ("snippet", schema_string("Matching text with the match marked.")),
            ("section_id", schema_string("Semantic section id, for scoped reads.")),
            ("matched_line", schema_integer("Line of the first match.")),
        ],
        &["document_path"],
    )
}

pub fn search_output_schema() -> Value {
    output_object(
        vec![
            ("query", schema_string("Effective query string.")),
            (
                "hits",
                schema_array(search_hit_output_schema(), "Structured search hits."),
            ),
        ],
        &["query", "hits"],
    )
}

pub fn status_output_schema() -> Value {
    output_object(
        vec![
            ("vault_root", schema_string("Vault root path.")),
            ("note_count", schema_integer("Indexed note count.")),
            (
                "attachment_count",
                schema_integer(
                    "Indexed attachment count: files other than notes, bases, canvases, and drawings.",
                ),
            ),
            (
                "canvas_count",
                schema_integer("Indexed canvas count; omitted when zero."),
            ),
            (
                "excalidraw_count",
                schema_integer("Indexed `.excalidraw` drawing count; omitted when zero."),
            ),
            ("cache_bytes", schema_integer("Cache file size in bytes.")),
            (
                "git_dirty",
                schema_boolean("Whether the git working tree is dirty."),
            ),
            ("graph_confidence", generic_report_output_schema()),
        ],
        &[
            "vault_root",
            "note_count",
            "attachment_count",
            "cache_bytes",
            "git_dirty",
        ],
    )
}

pub fn note_create_output_schema() -> Value {
    output_object(
        vec![
            (
                "path",
                schema_string("Vault-relative path of the new note."),
            ),
            ("created", schema_boolean("Whether the note was created.")),
            ("dry_run", schema_boolean("Set when nothing was written.")),
            ("commit", generic_report_output_schema()),
        ],
        &["path"],
    )
}

pub fn note_append_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Vault-relative note path.")),
            ("appended", schema_boolean("Whether text was added.")),
            (
                "created",
                schema_boolean("Whether the note was created first."),
            ),
            ("commit", generic_report_output_schema()),
        ],
        &["path"],
    )
}

pub fn note_patch_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Vault-relative note path.")),
            ("match_count", schema_integer("Matches replaced.")),
            ("dry_run", schema_boolean("Set when nothing was written.")),
            ("commit", generic_report_output_schema()),
        ],
        &["path"],
    )
}

pub fn note_info_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Vault-relative note path.")),
            ("word_count", schema_integer("Words in the note.")),
            ("backlink_count", schema_integer("Notes linking here.")),
            (
                "outgoing_link_count",
                schema_integer("Links out of the note."),
            ),
            (
                "tags",
                schema_array(serde_json::json!({"type": "string"}), "Tags on the note."),
            ),
        ],
        &["path"],
    )
}

pub fn note_set_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Vault-relative note path.")),
            ("dry_run", schema_boolean("Set when nothing was written.")),
            (
                "would_change",
                schema_boolean("For a dry run: whether the content would change."),
            ),
            ("commit", generic_report_output_schema()),
        ],
        &["path"],
    )
}

pub fn note_delete_output_schema() -> Value {
    output_object(
        vec![
            ("path", schema_string("Vault-relative note path.")),
            ("deleted", schema_boolean("Whether the note was deleted.")),
            ("dry_run", schema_boolean("Set when nothing was written.")),
            ("backlink_count", schema_integer("Notes that linked here.")),
        ],
        &["path"],
    )
}

pub fn web_search_output_schema() -> Value {
    output_object(
        vec![
            ("backend", schema_string("Search backend used.")),
            ("query", schema_string("The query.")),
            (
                "results",
                schema_array(
                    generic_report_output_schema(),
                    "Results with title, URL, and snippet.",
                ),
            ),
        ],
        &["query", "results"],
    )
}

pub fn web_fetch_output_schema() -> Value {
    output_object(
        vec![
            ("url", schema_string("Fetched URL.")),
            ("status", schema_integer("HTTP status.")),
            ("content_type", schema_string("Response content type.")),
            ("mode", schema_string("Extraction mode.")),
            ("content", schema_string("Fetched content.")),
            (
                "title",
                schema_string("Normalized page title of an HTML response, when it has one."),
            ),
            (
                "title_source",
                schema_string("Where the title came from: title, open_graph, or twitter."),
            ),
        ],
        &["url", "content"],
    )
}

pub fn config_get_output_schema() -> Value {
    output_object(
        vec![
            ("config", generic_report_output_schema()),
            ("section", serde_json::json!({"type": ["string", "null"]})),
        ],
        &["config"],
    )
}

pub fn config_set_output_schema() -> Value {
    output_object(
        vec![
            ("key", schema_string("Configuration key.")),
            ("updated", schema_boolean("Whether the value changed.")),
            ("dry_run", schema_boolean("Set when nothing was written.")),
        ],
        &["key"],
    )
}

pub fn index_scan_output_schema() -> Value {
    output_object(
        vec![
            ("mode", schema_string("Scan mode.")),
            ("added", schema_integer("Files added to the index.")),
            ("updated", schema_integer("Files re-indexed.")),
            ("deleted", schema_integer("Files removed from the index.")),
            ("unchanged", schema_integer("Files unchanged.")),
        ],
        &["mode"],
    )
}

pub fn note_move_input_schema() -> Value {
    schema_object(
        vec![
            ("note", schema_string("Note to move or rename.")),
            (
                "destination",
                schema_string("New vault-relative path (`.md` added when missing)."),
            ),
            (
                "dry_run",
                schema_boolean("Report the move and the link rewrites without changing files."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["note", "destination"],
    )
}

pub fn git_status_input_schema() -> Value {
    schema_object(Vec::new(), &[])
}

pub fn file_get_input_schema() -> Value {
    schema_object(
        vec![
            (
                "path",
                schema_string("Vault-relative path of any file, such as an attachment."),
            ),
            (
                "offset",
                schema_integer(
                    "Byte offset to start at (default 0); follow `next_offset` for the rest.",
                ),
            ),
            (
                "limit_bytes",
                schema_integer("Bytes to return (default 262144, at most 1048576)."),
            ),
        ],
        &["path"],
    )
}

pub fn file_put_input_schema() -> Value {
    schema_object(
        vec![
            (
                "path",
                schema_string("Vault-relative path of a non-Markdown file, such as an image or PDF."),
            ),
            ("content", schema_string("File content, as text or base64.")),
            (
                "encoding",
                schema_string_enum("How `content` is encoded (default utf8).", &["utf8", "base64"]),
            ),
            (
                "overwrite",
                schema_boolean("Replace an existing file instead of refusing."),
            ),
            (
                "expected_hash",
                schema_string("`content_hash` from `file_get`; refuse with stale_content if the file changed."),
            ),
            (
                "dry_run",
                schema_boolean("Validate without writing."),
            ),
            (
                "no_commit",
                schema_boolean("Suppress auto-commit for this mutation."),
            ),
        ],
        &["path", "content"],
    )
}

pub fn empty_input_schema() -> Value {
    schema_object(Vec::new(), &[])
}

pub fn git_diff_input_schema() -> Value {
    schema_object(
        vec![(
            "path",
            schema_string("Vault-relative path to limit the diff to; omit for every change."),
        )],
        &[],
    )
}

pub fn git_log_input_schema() -> Value {
    schema_object(
        vec![
            (
                "limit",
                schema_integer("Commits per page, newest first (default 20, at most 200)."),
            ),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
            (
                "detail",
                schema_string_enum("`concise` (default): short commit, time, summary, author. `full`: every field.", &["concise", "full"]),
            ),
        ],
        &[],
    )
}

pub fn git_blame_input_schema() -> Value {
    schema_object(
        vec![
            ("path", schema_string("Vault-relative file to blame.")),
            (
                "limit",
                schema_integer("Lines per page (default 200, at most 2000)."),
            ),
            (
                "cursor",
                schema_string("Opaque `page.next_cursor` from the previous page; omit for the first page."),
            ),
            (
                "detail",
                schema_string_enum("`concise` (default): line ranges per commit. `full`: one entry per line with its text.", &["concise", "full"]),
            ),
        ],
        &["path"],
    )
}

pub fn git_commit_input_schema() -> Value {
    schema_object(
        vec![
            ("message", schema_string("Commit message.")),
            (
                "paths",
                schema_array(
                    schema_string("Vault-relative file path."),
                    "Files to commit. In the vault, name them or pass `all`; in a `changeset`, everything is committed when omitted.",
                ),
            ),
            (
                "all",
                schema_boolean("Commit every uncommitted change in the vault, including other writers' edits; check `git_status` first."),
            ),
        ],
        &["message"],
    )
}

pub fn changeset_begin_input_schema() -> Value {
    schema_object(
        vec![(
            "title",
            schema_string("Short description of the change, shown in `changeset_list`."),
        )],
        &[],
    )
}

pub fn changeset_id_input_schema() -> Value {
    schema_object(
        vec![(
            "id",
            schema_string("Changeset id, as `changeset_begin` returned it."),
        )],
        &["id"],
    )
}

pub fn changeset_list_input_schema() -> Value {
    schema_object(Vec::new(), &[])
}

pub fn changeset_land_input_schema() -> Value {
    schema_object(
        vec![
            ("id", schema_string("Changeset id, as `changeset_begin` returned it.")),
            (
                "message",
                schema_string(
                    "Commit message for changes still uncommitted in the changeset; without one, uncommitted changes refuse the landing.",
                ),
            ),
        ],
        &["id"],
    )
}

pub fn operation_get_input_schema() -> Value {
    schema_object(
        vec![(
            "id",
            schema_string("Operation id, from the `operation_id` of an `indeterminate` error."),
        )],
        &["id"],
    )
}

/// Add the optional `changeset` argument to a tool's input schema.
pub fn with_changeset_argument(mut schema: Value) -> Value {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert(
            "changeset".to_string(),
            schema_string(
                "Work in this changeset (an id from `changeset_begin`) instead of the vault.",
            ),
        );
    }
    schema
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_schemas_keep_required_fields_and_closed_inputs() {
        let note = note_get_input_schema();
        let search = search_input_schema();
        let tasks = task_query_input_schema();

        assert_eq!(note["additionalProperties"], json!(false));
        assert_eq!(note["required"], json!(["note"]));
        assert_eq!(search["required"], json!(["query"]));
        assert_eq!(search["properties"]["limit"]["type"], "integer");
        assert!(tasks
            .get("required")
            .is_none_or(|required| required == &json!([])));
        assert_eq!(tasks["properties"]["query"]["type"], "string");
    }
}
