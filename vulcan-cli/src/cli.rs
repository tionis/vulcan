use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use vulcan_core::verbosity::{Verbosity, VERBOSITY_ENV};

const ROOT_AFTER_HELP: &str = "\
Quick start:
  vulcan query 'from notes where status = \"open\"'    Query by property
  vulcan search \"meeting notes\"                       Full-text search
  vulcan today                                         Open today's daily note
  vulcan note create Projects/new-idea.md              Create a note
  vulcan render README.md                              Render markdown in the terminal
  vulcan plugin list                                   Inspect registered JS plugins
  vulcan run                                           Start the JS REPL

Choosing a vault (default: discovered from the current directory):
  vulcan --vault personal today                        A registered vault, by ID
  vulcan --root ~/notes today                          A vault root directory
  vulcan -C ~/notes/Projects today                     Run from a directory, like git -C

Command groups (run `vulcan help` for the full grouped reference):
  Notes:       note, inbox, template, data-template
  Query:       query, search, ls, backlinks, links
  Refactor:    refactor, move, rename-property
  Tasks:       tasks, kanban
  Periodic:    today, daily, periodic
  Plugins:     bases, dataview
  Analysis:    graph, suggest, doctor
  Index:       index, vectors, cache, repair
  Interactive: browse, edit, open
  Scripting:   run, web, render, plugin, tool, skill
  AI/MCP:      mcp
  Git/sync:    git, sync, changes
  Automation:  saved, automation, export, integration, checkpoint
  Setup:       init, vault, agent, config, trust, self-update
  Reference:   help, describe, completions, status

Reference:
  vulcan help <command>              Integrated help for any command
  vulcan help --search <keyword>     Search all help topics
  vulcan query --help                DQL syntax and field reference
  vulcan search --help               Search query syntax and filters
  Machine-readable schema: vulcan describe

Freshness:
  Override automatic cache refresh with --refresh <off|blocking|background>

Color:
  --color always|never|auto   Force or suppress ANSI color output (default: auto)
  NO_COLOR env var also suppresses color when set";

const AGENT_COMMAND_AFTER_HELP: &str = "\
Notes:
  `agent install` writes the bundled `AGENTS.md` template and the default Vulcan skills.
  `agent print-config` emits runtime-oriented wrapper snippets, command examples, and folder paths.
  `agent import` previews or applies imports from common external harness layouts such as `CLAUDE.md`,
  `.claude/commands/`, `.codex/prompts/`, and `.gemini/skills/`.
  Skills are installed in the harness-friendly layout `.agents/skills/<name>/SKILL.md`.
  Bundled skills marked with `metadata.vulcan.managed: true` are refreshed automatically.
  Same-name skills without that marker are preserved as user-owned packages; use `--reset <skill>` to replace and enroll one explicitly.
  Remove the marker before customizing a bundled skill to opt out of future refreshes.
  AGENTS.md is a create-only scaffold.
  `--overwrite` force-refreshes all bundled skill names and should only be used after reviewing collisions.

Examples:
  vulcan agent install --dry-run
  vulcan --root wiki agent install --target .
  vulcan agent install
  vulcan agent install --reset publishing-and-export
  vulcan agent print-config --runtime pi
  vulcan agent print-config --runtime codex
  vulcan agent import
  vulcan agent import --apply
  vulcan agent import --apply --symlink
  vulcan init --agent-files";

const SKILL_COMMAND_AFTER_HELP: &str = "\
Notes:
  Skill visibility follows the active permission profile's read filter.
  External runtimes should call `skill list` up front and `skill get <name>` on demand.
  Skill names are normalized from folder names, but `skill get` also accepts the relative path.
  Skill command execution requires a trusted vault: `vulcan trust add`.
  Generated skill command scripts use `#!/usr/bin/env -S vulcan skill exec`, so
  `./scripts/name.js --help` shows the executable command contract.
  `skill run` and `skill exec` accept `--arg key=value` for string fields and
  `--arg-json key=json` for typed fields; use `--arg-file key=path` or
  `--arg-json-file key=path` for larger fields. Use `-` as the path to read
  that field from stdin. These flags merge into the input object.

Examples:
  vulcan skill list
  vulcan --output json skill list
  vulcan skill get note-operations
  vulcan skill get weekly-review
  vulcan skill show daily-review
  vulcan skill commands daily-review
  vulcan skill run daily-review prepare-day --input-json '{\"date\":\"2026-05-05\",\"dryRun\":true}'
  vulcan skill run daily-review prepare-day --arg date=2026-05-05 --arg-json dryRun=true
  jq '.messages' chat.json | vulcan skill run conversation-export export --arg title=Chat --arg-json-file messages=-
  .agents/skills/daily-review/scripts/prepare-day.js --input-json '{\"date\":\"2026-05-05\"}'
  .agents/skills/daily-review/scripts/prepare-day.js --arg date=2026-05-05 --arg-json dryRun=true
  vulcan skill validate
  vulcan skill init my-skill --starter-command hello";

const TOOL_COMMAND_AFTER_HELP: &str = "\
Notes:
  Tools are the callable registry view over Agent Skills-compatible commands declared
  in `SKILL.md` under `metadata.vulcan.commands` with `expose: true`.
  Author tools with `vulcan skill init --starter-command` or by editing skill command
  metadata directly.
  Tool execution requires a trusted vault: `vulcan trust add`.
  `tool run` defaults to `{}` input when no `--input-json` or `--input-file` is provided.
  Tools may declare custom CLI aliases and flags in `metadata.vulcan.commands[].cli`.
  Custom flags are only an input adapter; the final JSON still uses the tool schema.
  CLI metadata supports typed flags, repeated array flags, nested fields, and value completions.
  `tool test` supports inline examples, fixture files relative to the skill directory,
  JSON path diffs for expected-output mismatches, `--all`, `--update-expected`,
  and `--profile` permission checks.
  `tool lint --fix` only applies safe packaging repairs such as shebang normalization
  and executable-bit fixes; mutation-capable tools should expose dry-run examples.

Examples:
  vulcan tool list
  vulcan tool show skill_conversation_export_export
  vulcan tool help conversation-export
  vulcan tool init meeting-summary --description 'Summarize a meeting transcript'
  vulcan tool init append-log --template mutation
  vulcan tool lint conversation-export
  vulcan tool test conversation-export --example dry-run-cli
  vulcan tool test --all --profile daily-wiki-agent
  vulcan tool test conversation-export --example transcript-fixture --update-expected
  vulcan tool compat conversation-export --surface cli,mcp
  vulcan tool types conversation-export
  vulcan tool types --all
  vulcan tool ci --profile daily-wiki-agent
  vulcan tool run skill_conversation_export_export --input-json '{\"title\":\"Chat\",\"transcript\":\"User: hi\"}'
  vulcan tool run conversation-export --title Chat --user Hello --assistant 'Some message'

See also:
  `vulcan skill` — author, validate, and execute skill commands";

const RENDER_COMMAND_AFTER_HELP: &str = "\
Notes:
  `render` defaults to Vulcan's terminal markdown renderer, wrapped to the terminal width.
  Files inside the vault are evaluated first: inline Dataview expressions and `dataview`,
  `tasks`, and `.base` embeds show their results. `dataviewjs` blocks follow
  `--dataviewjs off|static|on`. Without the flag they run in the strict sandbox, or fully
  (still never writing) in a vault trusted with `vulcan trust`; the vault's
  `dataview.render_dataview_js` can lower that, and its `on` needs trust. `--raw` skips evaluation in terminal mode.
  `render --mode html` uses the same HTML pipeline as `note get --mode html`.
  When stdout is not a TTY, the rendered output is emitted without ANSI escapes.
  Use `--output markdown` with terminal mode to print the evaluated markdown
  (or, with `--raw`, the original source unchanged).

Examples:
  vulcan render Dashboard.md
  vulcan render --dataviewjs on Dashboard.md
  vulcan render --raw Dashboard.md
  vulcan render --mode html README.md
  cat README.md | vulcan render
  vulcan --output markdown render Dashboard.md";

const NOTES_COMMAND_AFTER_HELP: &str = "\
Sort keys:
  Any property key, or one of file.path, file.name, file.ext, file.mtime

\
Filter syntax:
  Repeat --where to combine filters with AND.
  Form: <field> <operator> <value>
  There is no OR or parenthesized filter syntax in --where today.

Fields:
  <property-key>
  file.path | file.name | file.ext | file.mtime

Operators:
  = | > | >= | < | <=
  starts_with   text fields only
  contains      list properties only

Values:
  text: done, \"In Progress\", 'Rule Index'
  booleans: true, false
  null: null
  numbers: 42, 3.5
  dates: 2026-03-01 or 2026-03-01T09:30:00Z
  file.mtime: integer milliseconds since the Unix epoch

Examples:
  vulcan query --where 'status = done'
  vulcan query --where 'tags contains sprint'
  vulcan query --where 'file.path starts_with \"Projects/\"' --sort due

See also:
  `vulcan note` — single-note CRUD (get, set, create, append, patch, delete, rename)
  `vulcan query` — full DQL query language with FROM/WHERE/SELECT/ORDER BY
  `vulcan help filters` — complete filter grammar reference";

const SEARCH_COMMAND_AFTER_HELP: &str = "\
Search query syntax:
  plain terms are ANDed: dashboard status
  group terms with parentheses: (dashboard or summary) release
  quoted phrases stay together: \"owned by\"
  use `or` between positive terms: dashboard or summary
  prefix a term or phrase with - to exclude it: dashboard -draft -\"old version\"
  negate grouped terms too: dashboard -(draft archived)
  scope terms to one line, block, or heading section:
    line:(mix flour), block:(release notes), section:(dog cat)
  inline filters on unquoted positive terms:
    tag:index
    path:People/
    has:status
    property:status
    [aliases]
    [status:done]
    /\\d{4}-\\d{2}-\\d{2}/
    path:/2026-03-\\d{2}/
    file:meeting
    content:release
    match-case:Bob
    ignore-case:Bob
    task:docs
    task-todo:followup
    task-done:ship

Notes:
  Use --where for typed property filters and list membership.
  --explain prints the parsed boolean tree plus active filters.
  Use --raw-query to pass SQLite FTS5 syntax through unchanged.
  Use --regex for an explicit regex search without /pattern/ delimiters.

\
Filter syntax:
  Repeat --where to combine filters with AND.
  Form: <field> <operator> <value>
  There is no OR or parenthesized filter syntax in --where today.

Fields:
  <property-key>
  file.path | file.name | file.ext | file.mtime

Operators:
  = | > | >= | < | <=
  starts_with   text fields only
  contains      list properties only

Values:
  text: done, \"In Progress\", 'Rule Index'
  booleans: true, false
  null: null
  numbers: 42, 3.5
  dates: 2026-03-01 or 2026-03-01T09:30:00Z
  file.mtime: integer milliseconds since the Unix epoch

Examples:
  vulcan search 'dashboard \"release notes\" -draft'
  vulcan search 'tag:index path:People/ owned'
  vulcan search 'release [status:done]'
  vulcan search '/\\d{4}-\\d{2}-\\d{2}/'
  vulcan search 'file:meeting content:release'
  vulcan search 'section:(dog cat)'
  vulcan search 'task-todo:followup task-done:ship'
  vulcan search 'line:(mix flour) block:(oven timer)'
  vulcan search dashboard --where 'reviewed = true'
  vulcan search Bob --match-case
  vulcan search dashboard --sort path-desc
  vulcan search dashboard --sort modified-newest";

const REWRITE_COMMAND_AFTER_HELP: &str = "\
Scope selection:
  rewrite does a literal find/replace over notes selected by --where filters.
  Repeat --where to combine filters with AND.

\
Filter syntax:
  Repeat --where to combine filters with AND.
  Form: <field> <operator> <value>
  There is no OR or parenthesized filter syntax in --where today.

Fields:
  <property-key>
  file.path | file.name | file.ext | file.mtime

Operators:
  = | > | >= | < | <=
  starts_with   text fields only
  contains      list properties only

Values:
  text: done, \"In Progress\", 'Rule Index'
  booleans: true, false
  null: null
  numbers: 42, 3.5
  dates: 2026-03-01 or 2026-03-01T09:30:00Z
  file.mtime: integer milliseconds since the Unix epoch

Examples:
  vulcan rewrite --where 'status = draft' --find TODO --replace DONE --dry-run
  vulcan ls --tag project | vulcan refactor rewrite --stdin --find TODO --replace DONE
  vulcan rewrite --where 'file.path starts_with \"Projects/\"' --find alpha --replace beta";

const BASES_COMMAND_AFTER_HELP: &str = "\
Notes:
  view-* commands rewrite the parsed .base model instead of patching YAML text blindly.
  Mutating bases commands support --dry-run and --no-commit.
  `create` derives folder and equality frontmatter from the first view; the TUI `n` hotkey uses the current view.

Examples:
  vulcan bases eval release.base
  vulcan bases create release.base --title \"Launch Plan\"
  vulcan bases tui release.base
  vulcan bases view-add release.base Inbox --filter 'status = idea' --column file.name";

const BROWSE_COMMAND_AFTER_HELP: &str = "\
Browse modes:
  default      fuzzy note picker with live preview
  Ctrl-F       indexed full-text search with snippet preview
  Ctrl-T       tag filter mode
  Ctrl-P       property filter mode
  Ctrl-Y       periodic daily-note calendar mode
  /            return to fuzzy mode

Keys:
  Enter        edit the selected note
  Ctrl-N       create a new note
  Ctrl-R       move or rename the selected note
  Ctrl-B       open backlinks for the selected note
  Ctrl-O       open outgoing links for the selected note
  Ctrl-D       show doctor diagnostics for the selected note
  Ctrl-G       show git history for the selected file
  Esc          quit the browser

Notes:
  browse honors [scan].browse_mode in config; --refresh overrides it per invocation.
  `background` opens immediately on current cache contents, then reloads when the scan completes.
  Printable characters always extend the active query or prompt; browse actions use Enter or Ctrl shortcuts.
  Ctrl-E edits from fuzzy/tag/property modes; in Ctrl-F mode it toggles the explain pane.
  In Ctrl-F mode, Ctrl-S cycles result sort order and Alt-C toggles global match-case.
  In Ctrl-Y mode, arrows move by day, PageUp/PageDown change month, and typing YYYY-MM or YYYY-MM-DD jumps directly.
  In fuzzy/tag/property modes, `o` opens a selected Kanban board when the query is empty.
  After edits, creates, and moves, Vulcan rescans affected files and refreshes the browser.
  In backlinks/outgoing-link views, `o` opens the selected .base file in the Bases TUI.

Examples:
  vulcan browse
  vulcan --refresh background browse
  vulcan browse --no-commit";

const EDIT_COMMAND_AFTER_HELP: &str = "\
Behavior:
  If NOTE is omitted in an interactive terminal, Vulcan opens the note picker.
  With --new, Vulcan creates the target path first (appending .md when missing).

Notes:
  The editor is chosen from $VISUAL, then $EDITOR, then `vi`.
  After the editor exits, Vulcan runs an incremental scan of the edited file.

Examples:
  vulcan edit Projects/Alpha
  vulcan edit
  vulcan edit --new Inbox/Idea";

const NOTE_COMMAND_AFTER_HELP: &str = "\
Notes:
  `--check` runs non-blocking doctor-like diagnostics for the resulting note.
  Mutating note commands support --no-commit; `patch` also supports --dry-run.
  `note get --output json` returns content, parsed frontmatter, and selection metadata.
  `note get --mode html` renders the selected markdown through Vulcan's HTML pipeline.
  `note append --periodic <daily|weekly|monthly>` creates the target periodic note first when missing.
  Repeat `--var key=value` to satisfy QuickAdd-style `{{VALUE}}` / `{{VDATE:...}}` prompts in automation.

Examples:
  vulcan note outline Projects/Alpha
  vulcan note get Projects/Alpha --heading Status
  vulcan note get Projects/Alpha --section status@12
  vulcan note get Projects/Alpha --mode html
  vulcan note info Projects/Alpha
  vulcan note history Projects/Alpha --limit 5
  vulcan note set Projects/Alpha --no-frontmatter < body.md
  vulcan note create Inbox/Idea --template daily --frontmatter status=idea
  vulcan note append Projects/Alpha \"Shipped\" --after-heading \"## Log\"
  vulcan note checkbox Projects/Alpha --line 12 --state checked
  vulcan note append Projects/Alpha \"Pinned\" --prepend
  vulcan note append \"- {{VALUE}}\" --periodic daily --var value=\"Called Alice\"
  vulcan ls --tag project | vulcan note update --stdin --key status --value done
  vulcan ls --tag project | vulcan note unset --stdin --key due
  vulcan note delete Projects/Alpha --dry-run
  vulcan note rename Projects/Alpha Beta
  vulcan note patch Projects/Alpha --find TODO --replace DONE

See also:
  `vulcan query --where` — bulk property queries across matching notes
  `vulcan query` — full DQL query language with FROM/WHERE/SELECT/ORDER BY";

const QUERY_COMMAND_AFTER_HELP: &str = "\
Query DSL syntax:
  from notes
    [where <field> <op> <value> [and <field> <op> <value>...]]
    [select <field>[,<field>...]]
    [order by <field> [desc|asc]]
    [limit <n>]
    [offset <n>]

Operators:
  = | > | >= | < | <= | starts_with | contains | matches | matches_i

Formats:
  table   structured note rows (default)
  paths   one path per line
  detail  path, metadata summary, and content preview
  count   matched row count only

Shortcut filter syntax:
  Repeat --where to combine filters with AND.
  Form: <field> <operator> <value>
  There is no OR or parenthesized filter syntax in --where today.

Shortcut fields:
  <property-key>
  file.path | file.name | file.ext | file.mtime

Shortcut operators:
  = | > | >= | < | <= | starts_with | contains

Shortcut values:
  text: done, \"In Progress\", 'Rule Index'
  booleans: true, false
  null: null
  numbers: 42, 3.5
  dates: 2026-03-01 or 2026-03-01T09:30:00Z
  file.mtime: integer milliseconds since the Unix epoch

Shortcuts:
  Bare `query` defaults to `from notes`.
  `query --where ... --sort ...` builds a `from notes` query without writing DSL.
  `--language auto` detects Dataview DQL when the query starts with TABLE/LIST/TASK/CALENDAR.

Examples:
  vulcan query --list-fields
  vulcan query
  vulcan query --where 'status = done' --sort due
  vulcan query --format paths 'from notes where status = done'
  vulcan query --language dql 'TABLE status FROM #project'
  vulcan query --glob 'Projects/**' 'from notes'
  vulcan query 'from notes where file.name matches \"^2026-\"'
  vulcan query 'from notes where owner matches_i \"alice\"'";

const NOTE_GET_COMMAND_AFTER_HELP: &str = "\
Selectors:
  --mode <markdown|html>    render selected content as markdown (default) or HTML
  --section <id>          limit to one semantic section from `note outline`
  --heading <name>        limit to one heading section, including nested subheadings
  --block-ref <id>        limit to the block tagged with ^<id>
  --lines <range>         limit to a 1-based line range within the current selection
  --match <regex>         keep only lines matching the regex
  --context <n>           include N surrounding lines around each --match hit
  --no-frontmatter        strip a leading YAML frontmatter block from the output
  --raw                   print only the selected content without line numbers

Evaluation:
  --evaluate              replace Dataview, Tasks, and Bases embeds with their results
                          (markdown mode; HTML mode always evaluates)
  --dataviewjs <policy>   off, static (strict sandbox, deterministic), or on (configured
                          sandbox tier and permission profile); defaults to on in vaults
                          trusted with `vulcan trust` and static elsewhere, or the vault's
                          dataview.render_dataview_js (whose `on` needs trust)

Line range syntax:
  1-10    first ten lines
  50-     line 50 through the end
  -5      last five lines
  7       only line 7

Examples:
  vulcan note get Dashboard
  vulcan note get Dashboard --section tasks@9
  vulcan note outline Dashboard
  vulcan note get Dashboard --mode html
  vulcan note get Dashboard --evaluate --dataviewjs on
  vulcan note get Dashboard --heading Tasks --match TODO --context 1
  vulcan note get Dashboard --block-ref status-card
  vulcan note get Dashboard --lines 10-20 --raw";

const NOTE_OUTLINE_COMMAND_AFTER_HELP: &str = "\
Outline contents:
  frontmatter span        leading YAML block, if present
  sections                semantic read units with ids, titles, and absolute line spans
  block refs              ^block anchors with absolute line spans and containing section ids

Filters:
  --section <id>          focus the outline on one semantic section id
  --depth <n>             limit descendants relative to the current scope

Examples:
  vulcan note outline Dashboard --depth 2
  vulcan note outline Dashboard --section dashboard/tasks@9 --depth 1
  vulcan note get Dashboard --section tasks@9";

const NOTE_CHECKBOX_COMMAND_AFTER_HELP: &str = "\
Selectors:
  --section <id>          limit the checkbox search to one semantic section id
  --heading <name>        limit the checkbox search to one heading section
  --block-ref <id>        limit the checkbox search to one block
  --lines <range>         limit the checkbox search to a line range within the current selection

Targets:
  --line <n>              edit one checkbox by absolute line number
  --index <n>             edit the Nth checkbox in the current selection
  Without --line/--index, `note checkbox` requires exactly one checkbox in scope.

States:
  --state toggle          flip `[ ]` <-> `[x]` (default)
  --state checked         set the checkbox marker to `[x]`
  --state unchecked       set the checkbox marker to `[ ]`

Notes:
  This command only edits markdown checkbox markers. Use `vulcan tasks ...` for task-aware status, recurrence, or completion-date workflows.

Examples:
  vulcan note checkbox Dashboard --line 11
  vulcan note checkbox Dashboard --section dashboard/tasks@9 --index 1 --state checked
  vulcan note checkbox ./docs/ROADMAP.md --line 3309 --state unchecked --dry-run";

const GIT_COMMAND_AFTER_HELP: &str = "\
Notes:
  `commit` stages vault files only and skips `.vulcan/`.
  `diff` accepts an optional vault-relative path; without one it prints the full working-tree diff for eligible files.
  `blame` and path-scoped `diff` operate on vault-relative file paths, not note aliases.

Examples:
  vulcan git status
  vulcan git log --limit 5
  vulcan git diff Home.md
  vulcan git commit -m \"Update daily notes\"
  vulcan git blame Projects/Alpha.md";

const SYNC_COMMAND_AFTER_HELP: &str = "\
Notes:
  `sync clone` automatically selects a detached Android-shared layout in Termux.
  `sync termux-install` creates an Android job; `sync schedule show/set` inspects or changes its saved settings.
  Run/status/doctor work directly against the selected vault path and do not require a daemon or wiki registration.
  Sync moves committed history: it pulls and pushes the checked-out branch of remote `origin` by default.
  Uncommitted edits stay on the device; non-dry-run cycles snapshot them locally first, and push that
  snapshot to a per-device backup ref only with `sync.publish_device_backup = true`.
  In-progress Git operations pause synchronization.
  Pause/resume updates device-local automatic behavior only; manual run and status remain available.

Examples:
  vulcan sync clone https://git.example/wiki.git /storage/emulated/0/Documents/wiki --dry-run
  vulcan sync termux-install personal --period-minutes 30 --dry-run
  vulcan sync schedule show personal
  vulcan sync schedule set personal --period-minutes 60 --dry-run
  vulcan sync run
  vulcan sync run personal
  vulcan sync run --group daily
  vulcan sync status --all
  vulcan sync run --dry-run
  vulcan sync status
  vulcan sync doctor
  vulcan sync conflicts
  vulcan sync conflicts <conflict-id>
  vulcan sync conflicts-archive --older-than-days 7 --dry-run
  vulcan sync doctor --fix --dry-run
  vulcan sync ignore-device-files --dry-run
  vulcan sync devices list --wiki personal
  vulcan sync devices fetch <device-id> --wiki personal --dry-run
  vulcan sync devices prune-backup <device-id> --wiki personal --dry-run
  vulcan sync pause personal
  vulcan sync resume personal
  vulcan --root ./wiki sync run --remote origin";

const VAULT_COMMAND_AFTER_HELP: &str = "\
Notes:
  Registry state is device-local under the XDG Vulcan config directory.
  Registration is optional: `--root <path>` and `-C <dir>` work on unregistered vaults.
  `--vault <id>` selects a registered vault by ID from any directory.

Examples:
  vulcan vault clone https://git.example/wiki.git ~/vaults/wiki --id personal
  vulcan vault clone ssh://git@example/wiki.git /storage/wiki --git-dir ~/.local/share/vulcan/git/wiki --platform android-shared
  vulcan vault recover-git personal ssh://git@example/wiki.git --dry-run
  vulcan vault add personal ~/vaults/personal --group daily
  vulcan vault list --group daily
  vulcan vault show personal
  vulcan vault set personal --group mobile --remove-group desktop
  vulcan vault remove personal --dry-run";

const VAULT_DISCOVER_AFTER_HELP: &str = "\
Notes:
  Looks at the immediate subdirectories of each scan directory and reports the
  ones holding `.obsidian/`, `.vulcan/`, or a `.vulcan.toml` pointer. A plain
  folder of Markdown files is not proposed.
  Discovery never registers anything: for each new vault it suggests a free
  wiki ID and the `vulcan vault add` command to run. Vaults already registered
  are reported with their wiki ID.
  Without arguments it scans the directories remembered with
  `vulcan vault scan-dir add`.
";

const VAULT_ADD_AFTER_HELP: &str = "\
Notes:
  Registration tells Vulcan this vault exists on this device. `vulcan sync <wiki>`
  and the daemon operate on registered wikis, and `--vault <id>` selects one by
  ID; plain `--root <path>` commands keep working without registration.
  IDs are at most 64 characters: lowercase letters, digits, `-`, and `_`.
  The path must already exist; Git sync additionally needs a Git repository
  with the live remote configured. --git-init creates the repository first
  when the path is not inside one (no commit, no remote); a vault already
  inside a repository is left as it is.
  The repository's `origin` URL, when it has one, is recorded as the entry's
  `source` in daemon.toml, so the entry can clone the vault on another device
  (`vulcan daemon apply`), as `vault clone` records it.
  Preview with --dry-run first; --dry-run never writes registry state.

Device key:
  For an SSH remote, `vault add` also enrolls this device's key (created if
  needed): it checks whether the remote accepts it, authorizes it through the
  forge when you have a login or token, binds Git to it, and registers the
  device. It never asks a question and never fails the add; anything missing is
  reported as `pending` with the exact next step (`vulcan vault enroll <id>`
  finishes it). Use --no-device-key to leave authentication to your own SSH
  setup. Details: `vulcan help device-keys`.

Examples:
  vulcan vault add personal ~/vaults/personal --dry-run
  vulcan vault add personal ~/vaults/personal
  vulcan vault list
  vulcan sync status personal
  vulcan daemon start";

const VAULT_CLONE_AFTER_HELP: &str = "\
Notes:
  Clones the remote, then registers the new worktree exactly like `vault add`.
  The ID defaults to the destination directory name and follows the same rules.
  Preview with --dry-run first; --dry-run clones nothing and registers nothing.

Device key:
  For an SSH remote, the clone authenticates with this device's key when the
  remote already accepts it or this machine can authorize it through the forge
  (an OAuth login or API token); otherwise it uses your own SSH credentials as
  before and enrollment finishes as `pending` with the exact next step. It never
  asks a question. Use --no-device-key to skip it entirely. Details:
  `vulcan help device-keys`.

Examples:
  vulcan vault clone https://git.example/wiki.git ~/vaults/wiki --dry-run
  vulcan vault clone https://git.example/wiki.git ~/vaults/wiki --id personal
  vulcan vault list
  vulcan sync status personal";

const DAEMON_START_AFTER_HELP: &str = "\
Notes:
  The daemon only syncs registered wikis: `vulcan vault list` shows them,
  `vulcan vault add` and `vulcan vault clone` register more.
  Add -v/--verbose, before or after `start`, for per-sync operational lines.

Examples:
  vulcan daemon start
  vulcan --verbose daemon start
  vulcan daemon start --detach
  vulcan daemon status";

const DAEMON_COMMAND_AFTER_HELP: &str = "\
Notes:
  The daemon watches and periodically reconciles registered Git-backed wikis.
  Direct `vulcan sync run` remains available while the daemon is stopped.
  Runtime metadata and the companion credential stay in the device-local Vulcan state directory.

Examples:
  vulcan daemon install --dry-run
  vulcan daemon install
  vulcan daemon start
  vulcan daemon start --detach
  vulcan daemon status --output json
  vulcan daemon companion install personal --dry-run
  vulcan daemon companion install personal
  vulcan daemon companion --reveal-token --output json
  vulcan daemon stop
  vulcan daemon uninstall --dry-run";

const WEB_ARCHIVE_AFTER_HELP: &str = "\
Notes:
  Finds external http(s) URLs in Markdown links, reference links, autolinks, HTML <a> elements,
  bare URLs, and (when the profile enables them) images and frontmatter properties, then records
  an archive snapshot for each: an annotation link after the original (`append`, the default),
  the destination swapped for the snapshot (`replace`), or a frontmatter list (`frontmatter`).
  URLs in frontmatter properties are recorded in `archive_<key>`, as Wayback Archiver does.
  A URL already followed by a snapshot of it is current; repeated runs change nothing. A link
  followed by a snapshot of another URL, several matching snapshots during --recapture, or a
  recording target that holds something else is reported for review and left alone.
  Profiles live in `[web.archive.profiles.<name>]` (shared); provider endpoints, credential
  variable names, timeouts, and retries in `[web.archive.providers]` in `.vulcan/config.local.toml`.
  Wayback captures need Save Page Now keys in the environment (VULCAN_WAYBACK_ACCESS_KEY and
  VULCAN_WAYBACK_SECRET_KEY unless configured); archive.today only looks snapshots up.
  --dry-run plans from the notes alone: no provider is contacted and nothing is written.
  Each note is written once its URLs are resolved, so an interrupted run keeps its progress and
  the next run continues; URLs over the budget (`max_urls`, --max-urls) are reported as deferred.
  Notes annotated by Obsidian's Wayback Archiver plugin are read as they are; migrating from it,
  `vulcan config import wayback-archiver` copies its profiles (never its Save Page Now keys).

Examples:
  vulcan web archive --dry-run
  vulcan web archive --note Reading/Article.md
  vulcan web archive 'from notes where file.tags contains \"sources\"' --profile research
  vulcan web archive --mode lookup --record frontmatter --url https://example.com/
  vulcan web archive --recapture --max-urls 20
";

const WEB_COLLAB_RECOVERIES_AFTER_HELP: &str = "\
Notes:
  A recovery record holds a co-edited note's text that could not be saved to the note: the note
  was deleted or moved outside Vulcan while open, its saves were refused for 24 hours, or a crash
  left it unclear whether a save happened. Records stay on this device until restored or discarded,
  count against the co-editing quota, and are listed by `vulcan doctor` (`collab-recovery`).
  Records are listed for notes the permission profile may read; restoring and discarding need
  write access to the record's path.

Examples:
  vulcan web collab recoveries
  vulcan web collab recoveries --restore 01JF3Q8Z5W7N4X2B6C9D0E1F2G --dry-run
  vulcan web collab recoveries --discard 01JF3Q8Z5W7N4X2B6C9D0E1F2G
";

const WEB_COMMAND_AFTER_HELP: &str = "\
Notes:
  `web search` reads backend settings from `[web.search]` in `.vulcan/config.toml`.
  `disabled` intentionally turns off `web search` and `web.search()` while leaving `web fetch` available.
  `duckduckgo` is the default backend and works without an API key.
  `auto` prefers Kagi, Exa, Tavily, Brave, then Ollama when their API key env vars are set, and falls back to DuckDuckGo.
  `web fetch --mode markdown` uses `rs-trafilatura` main-content extraction.
  If no readable main content can be extracted, retry with `--mode html` or `--mode raw`.
  `web fetch` uses a Vulcan user-agent and performs a best-effort robots.txt check before fetching.

Examples:
  vulcan web search \"release notes\" --limit 5
  vulcan web search \"release notes\" --backend duckduckgo
  vulcan web search \"release notes\" --backend ollama
  vulcan web fetch https://example.com --mode markdown
  vulcan web fetch https://example.com --mode raw --save page.bin";

const DIFF_COMMAND_AFTER_HELP: &str = "\
Comparison source:
  --since <checkpoint> compares against a named checkpoint.
  Otherwise, git-backed vaults compare the note against git HEAD.
  Without git, Vulcan reports cache-level changes since the last scan.

Notes:
  Git-backed diffs include unified diff text in human and JSON output.
  Cache-backed diffs report which note, link, property, or embedding records changed.

Examples:
  vulcan diff Projects/Alpha
  vulcan diff --since weekly Projects/Alpha
  vulcan diff";

const INBOX_COMMAND_AFTER_HELP: &str = "\
Configuration:
  Inbox settings live under [inbox] in .vulcan/config.toml.
  path       relative note path to append to
  format     entry template; supports {text}, {date}, {time}, {datetime}
  timestamp  prepend the current datetime automatically
  heading    optional heading to append under (created if missing)

Input:
  Pass TEXT directly, use `-` to read from stdin, or use --file <PATH>.
  Vulcan creates the inbox note automatically when it does not exist.

Examples:
  vulcan inbox \"Call Alice about launch notes\"
  echo \"idea\" | vulcan inbox -
  vulcan inbox --file scratch.txt";

const DATA_TEMPLATE_COMMAND_AFTER_HELP: &str = "\
Examples:
  vulcan data-template render book --data book.json
  curl -s https://example.com/api/book | vulcan data-template render book --data -
  vulcan data-template render Templates/Data/book.knap.md --data book.json --output json
  vulcan data-template check book
  vulcan note create Books/Dispossessed --data-template book --data book.json --dry-run

Data templates are not note templates: they render only the data they are given, with no vault
context. Files named *.knap.md or *.knap, and the files in the [data_templates] folder, are not
indexed as notes. See `vulcan help templates`.";

const TEMPLATE_COMMAND_AFTER_HELP: &str = "\
Template source:
  Templates live under .vulcan/templates as regular .md files.
  If .obsidian/templates.json or the Templater plugin configures a template folder, Vulcan lists those folders too.
  When the same template exists in both places, .vulcan/templates takes precedence.
  NAME can be the full filename or the filename stem.

Variables:
  {{title}} {{date}} {{time}} {{datetime}} {{uuid}}
  {{date:YYYY-MM-DD}} {{time:HH:mm}} {{date:dddd, MMMM Do YYYY}}
  <% tp.file.title %> <%* tR += tp.date.now() %> <%+ tp.frontmatter.status %>

Configuration:
  Default template date/time formats live under [templates] in .vulcan/config.toml.
  date_format applies to {{date}} and time_format applies to {{time}}.
  web_allowlist gates tp.web.request()/tp.obsidian.requestUrl() hosts.

Notes:
  If --path is omitted, Vulcan creates <date>-<template-name>.md in the vault root.
  In an interactive terminal, the new note is opened in $VISUAL/$EDITOR after rendering.
  --engine auto detects <% ... %> tags and switches to the Templater-compatible renderer.
  tp.system.prompt()/suggester() and QuickAdd {{VALUE}} read --var key=value first, then ask
  in an interactive terminal; without either they fail with the --var key to pass.
  `template show NAME` lists a template's inputs and their --var keys.
  Errors name the template line; see `vulcan help templates` for the full Templater guide.
  `template insert` appends by default; use --prepend to insert after frontmatter instead.
  If the insert target note is omitted in an interactive terminal, Vulcan opens the note picker.
  `template preview` renders without writing files and disables mutating tp.file.* helpers.

Examples:
  vulcan template --list
  vulcan template daily --path Daily/2026-03-26 --engine auto
  vulcan template meeting
  vulcan template insert daily Projects/Alpha --var project=Vulcan
  vulcan template insert daily --prepend
  vulcan template preview daily --path Journal/Today";

const OPEN_COMMAND_AFTER_HELP: &str = "\
Behavior:
  Resolves NOTE by path, filename, or alias.
  If NOTE is omitted in an interactive terminal, Vulcan opens the note picker.
  Launches obsidian://open?vault=<vault>&file=<path> through the platform opener.

Examples:
  vulcan open Projects/Alpha
  vulcan open Daily/2026-03-26
  vulcan open";

const RUN_COMMAND_AFTER_HELP: &str = "\
The JS runtime exposes the full vault API: query notes, search, read/write frontmatter,
call web APIs, and run DQL — all from a sandboxed rquickjs context.

Sandbox levels:
  strict   default — no filesystem or network access beyond vault APIs
  fs       allow filesystem access (read/write outside the vault)
  net      allow outbound HTTP requests
  none     no restrictions

Examples:
  vulcan run                                     Start interactive REPL
  vulcan run -e 'dql(\"from notes limit 5\")'     Evaluate a DQL snippet
  vulcan run -e 'notes({limit:3}).map(n=>n.path)' Inspect note paths
  vulcan run script.js                           Execute a script file
  vulcan run --eval-file prelude.js              Load a file then open REPL
  vulcan run --sandbox net -e 'web.search(\"rust async\")'  Web search
  vulcan run --no-startup                        Skip startup.js even if trusted
  cat query.js | vulcan run                      Pipe a script via stdin";

const PLUGIN_COMMAND_AFTER_HELP: &str = "\
Notes:
  Plugin files live under `.vulcan/plugins/` by default and are registered under `[plugins.<name>]`.
  `plugin set` can create registrations without editing TOML directly.
  Mutating plugin commands accept `--target <shared|local>`, `--dry-run`, and `--no-commit`.
  Event handlers are named after their subscription keys: `on_note_write`, `on_pre_commit`, etc.
  `on_note_write` and `on_pre_commit` are blocking hooks; throw an error to abort the operation.
  Other hooks are post-hooks: Vulcan logs failures as warnings but does not roll back the action.
  Trusted vaults are required for plugin execution.

Examples:
  vulcan plugin list
  vulcan plugin enable lint
  vulcan plugin disable lint
  vulcan plugin set lint --add-event on_pre_commit --sandbox strict
  vulcan plugin delete lint --dry-run
  vulcan plugin run lint
  vulcan --output json plugin list";

const DESCRIBE_COMMAND_AFTER_HELP: &str = "\
Notes:
  Bare `vulcan describe` prints a short guide to the machine-readable export modes.
  Use `--output json` for the recursive CLI schema, or `--format openai-tools|mcp`
  for protocol/tool-calling definitions.

Output:
  json-schema    runtime CLI schema with commands, options, defaults, and after-help text
  openai-tools   Curated OpenAI function-calling tool definitions
  mcp            Curated MCP protocol-native tool definitions

Examples:
  vulcan describe
  vulcan --output json describe
  vulcan describe --format openai-tools
  vulcan describe --format mcp
  vulcan --permissions readonly describe --format mcp
  vulcan --output json describe > vulcan-schema.json";

const HELP_COMMAND_AFTER_HELP: &str = "\
Topics:
  Commands: help query, help note get, help refactor
  Concepts: help filters, help query-dsl, help mdbase, help getting-started, help examples

Examples:
  vulcan help
  vulcan help query
  vulcan help note get --output json
  vulcan help --search graph";

const COMPLETIONS_COMMAND_AFTER_HELP: &str = "\
Notes:
  Bash, Fish, and Zsh completions include vault-aware dynamic candidates.
  Skill commands with metadata.vulcan.commands[].cli complete under `vulcan tool run`.

Examples:
  vulcan completions bash > ~/.local/share/bash-completion/completions/vulcan
  vulcan completions fish > ~/.config/fish/completions/vulcan.fish";

const DATAVIEW_COMMAND_AFTER_HELP: &str = "\
Examples:
  vulcan dataview inline Dashboard
  vulcan --output json dataview inline Projects/Alpha
  vulcan dataview query 'TABLE status FROM \"Projects\"'
  vulcan dataview query-js 'dv.current()' --file Dashboard
  vulcan dataview eval Dashboard --block 0";

const TASKS_COMMAND_AFTER_HELP: &str = "\
Notes:
  `tasks query` uses the Tasks DSL.
  `tasks list --filter` accepts either the Tasks DSL or a Dataview expression (`and`/`or` or `&&`/`||`).
  As in Dataview, a missing field compares below every value: write `review != null and review <= date(\"2026-12-31\")`.
  `tasks list --source tasknotes` limits results to file-backed TaskNotes; `inline` keeps embedded checklist tasks only.
  `tasks list` excludes archived TaskNotes by default; pass `--include-archived` to include them.
  `tasks list` defaults `--source` from `[tasks] default_source` in `.vulcan/config.toml`.
  Vault task defaults under [tasks] in `.vulcan/config.toml` also apply to Tasks queries.

Examples:
  vulcan tasks add \"Buy groceries tomorrow @home\"
  vulcan tasks create \"Call Alice tomorrow\" --in Inbox
  vulcan tasks reschedule Write\\ Docs --due 2026-04-12
  vulcan tasks query 'not done'
  vulcan tasks eval Dashboard --block 0
  vulcan tasks list
  vulcan tasks list --source tasknotes --status in-progress --sort-by due
  vulcan tasks list --filter 'completed && file.name = \"Alpha\"'
  vulcan tasks next 5 --from 2026-03-29
  vulcan tasks blocked
  vulcan tasks graph";

const CONFIG_COMMAND_AFTER_HELP: &str = "\
Notes:
  `config show` merges built-in defaults with `.vulcan/config.toml` and `.vulcan/config.local.toml` when present.
  A key Vulcan does not know (one a newer Vulcan wrote, or a misspelling) is ignored and reported by `vulcan doctor`; the rest of the file still applies. Permission profiles stay strict: an unknown key there rejects the file. A known key with a value of another type (a table where an older Vulcan expects a list) is an error that stops the file from loading, so a vault synced to devices on older versions should only use new keys, not new forms of old ones (for example `[hub.role_descriptions]` rather than `[hub.roles.<role>]` tables).
  `config list` is derived from the schema registry used by config mutation commands and the settings TUI.
  `config edit` requires an interactive terminal, is schema-driven, and can edit shared or local overrides before saving.
  Templater creation-rule rows have structured editors; folder fields suggest vault directories and still accept manual paths.
  `config set` and `config unset` accept `--target <shared|local|device>`; `device` writes this device's `daemon.toml`. Quote strings when the shell would otherwise strip them.
  Use `config alias ...`, `config permissions profile ...`, `plugin set`, and `export profile ...` when a dedicated command is available.
  Import commands preserve unrelated config sections and overwrite the mapped target keys.
  Import flags: --preview/--dry-run, --apply, --target <shared|local>, --no-commit
  Use `config import --all` to apply every detected importer in registry order.
  Use `config import --list` to inspect detectable sources without writing.
  TaskNotes import migrates recognized generated mdbase 0.2 assets to 0.3 and disables the
  legacy generator so it cannot overwrite the migrated type; always preview this control-file change.
  When git auto-commit is enabled for mutations, config edits, config CRUD, plugin config changes, and config imports participate like other mutating commands.

Examples:
  vulcan config show
  vulcan config list web
  vulcan config show periodic.daily
  vulcan config get periodic.daily.template
  vulcan config edit
  vulcan config set periodic.daily.template \"Templates/Daily\"
  vulcan config set web.search.backend brave --target local
  vulcan config unset web.search.backend --target local
  vulcan config alias set ship \"query --where 'status = shipped'\"
  vulcan config permissions profile create agent --clone readonly
  vulcan config permissions profile set agent network '{ allow = true, domains = [\"example.com\"] }'
  vulcan config import core --preview
  vulcan config import core --apply
  vulcan config import dataview
  vulcan config import kanban
  vulcan config import --all --preview
  vulcan config import --list
  vulcan config import periodic-notes
  vulcan config import quickadd
  vulcan config import tasknotes --preview
  vulcan config import tasks --preview
  vulcan config import templater --target local
  vulcan --output json config get web.search.backend
  vulcan --output json config list plugins
  vulcan --output json config show web.search
  vulcan --output json config import tasks";

const SAVED_COMMAND_AFTER_HELP: &str = "\
Notes:
  Saved report definitions live under .vulcan/reports.
  `saved run` uses the same execution path as the one-shot commands and supports the same export options.
  Use `automation run` when you want saved reports plus health checks in one non-interactive step.

Examples:
  vulcan saved create search weekly dashboard --where 'reviewed = true' --description 'weekly dashboard'
  vulcan saved create notes active --where 'status = active' --sort due
  vulcan saved list
  vulcan saved delete weekly
  vulcan saved run weekly --export jsonl --export-path exports/weekly.jsonl
  vulcan automation run weekly --scan --doctor";

const AUTOMATION_COMMAND_AFTER_HELP: &str = "\
Notes:
  `automation run` is intended for CI, cron jobs, and other non-interactive workflows.
  Pass saved report names positionally, or use --all / --all-reports to run everything in .vulcan/reports.
  `--fail-on-issues` returns exit code 2 when checks complete but still report problems.

Examples:
  vulcan automation list
  vulcan automation run weekly --scan --doctor
  vulcan automation run --all --verify-cache --repair-fts --fail-on-issues

See also:
  `vulcan saved` — create and manage report definitions
  `vulcan help reports` — conceptual overview of the report system";

const DAILY_COMMAND_AFTER_HELP: &str = "\
Dates:
  Every DATE argument accepts YYYY-MM-DD, today, yesterday, tomorrow, signed offsets
  (-1, +3, -2w, -1m), and `last <weekday>` / `next <weekday>`. Relative dates use the
  local calendar day.

Notes:
  Without a subcommand in an interactive terminal, `daily` opens the calendar picker.
  `open` creates the note from the configured template when missing, then opens the editor.
  `today` is shorthand for `open today`.
  `latest` reads the newest existing configured daily note; it does not mean today.
  `list --week` and `list --month` expand around the current date using the configured periodic week start.
  `show` defaults to today. `append` creates the daily note first when it does not exist.

Examples:
  vulcan daily
  vulcan daily open yesterday
  vulcan daily open 2026-04-03 --no-edit
  vulcan daily open -2 --dry-run
  vulcan daily calendar 2026-04
  vulcan daily today
  vulcan daily latest
  vulcan daily show \"last friday\"
  vulcan daily list --week
  vulcan daily export-ics --month --path Journal.ics
  vulcan daily append \"Called Alice\" --heading \"## Log\" --date yesterday";

const PERIODIC_COMMAND_AFTER_HELP: &str = "\
Behavior:
  `periodic <type> [date]` opens or creates the configured periodic note for that date.
  `periodic weekly [date]` and `periodic monthly [date]` open weekly and monthly notes.

Examples:
  vulcan periodic weekly
  vulcan periodic monthly 2026-04-03 --no-edit
  vulcan periodic yearly 2026-01-01
  vulcan periodic list --type daily
  vulcan periodic gaps --type daily --from 2026-04-01 --to 2026-04-07";

const TODAY_COMMAND_AFTER_HELP: &str = "\
Behavior:
  `today` is a top-level alias for `daily today`.
  It opens or creates the configured daily note for the current date.

Examples:
  vulcan today
  vulcan today --no-edit";

const LINT_COMMAND_AFTER_HELP: &str = "\
Notes:
  `lint language` sends the selected notes' prose to the language checker configured in
  `[language_check]` (a LanguageTool server; there is no default endpoint) and reports each
  issue with its byte range, line, column, rule, and replacements. Frontmatter, code, math,
  HTML, comments, URLs, tags, block ids, inline field keys, callout markers, template
  expressions, wikilink targets, and generated navigation regions are never sent as prose;
  `ignore_syntax`, `ignore_patterns`, and `ignore_paths` exclude more. Notes may set their
  language with the `lang` property or LanguageTool's `lt-*` properties. Checking never writes,
  and scans, doctor, exports, and the daemon never check.
  `lint apply` applies accepted suggestions from a saved `lint language --output json` report
  without asking the checker. A note changed since the report, a range that no longer reads its
  text, overlapping edits, and ranges touching Markdown syntax are refused; the rest are written
  together. Preview with `--dry-run`.
  Exit codes: `lint language` exits 1 when a request failed and, with `--exit-code`, 2 when it
  found issues.

Examples:
  vulcan lint language
  vulcan lint language 'from notes where file.folder = \"Drafts\"' --profile german
  vulcan --output json lint language Drafts/Post.md > report.json
  vulcan lint apply report.json --accept 1f2e3d4c5b6a --accept 0a9b8c7d6e5f=2 --dry-run
  vulcan lint apply report.json --all
";

const ASSETS_COMMAND_AFTER_HELP: &str = "\
Notes:
  `localize` finds remote images (`![](https://...)`, `![[https://...]]`, `<img src>` and
  `srcset`, and the frontmatter fields in `assets.localize.frontmatter_fields`) and `data:`
  images, stores each as an attachment, and rewrites only the references whose file was written
  and verified. Failed downloads keep their remote references. Files are named by content hash
  unless `assets.localize.name` says otherwise, and never overwrite a different file.
  Downloads check the permission profile's network grant on every redirect, refuse private
  addresses and plain HTTP by default, and are capped by `assets.localize.max_bytes`.
  `--dry-run` sends no request and reads no secret. Scans, doctor, and exports never download.
  `--credentials` sends a `config.local.toml` profile's headers or cookies to its domains; a
  profile with a `browser` source reads a browser's cookie store (Firefox, Chrome, Chromium,
  Brave, Edge), which needs the permission profile's `browser_cookies`.
  Configure with `[assets.localize]`; `vulcan config import local-images-plus` seeds it.
  `convert --to png|jpeg|webp` re-encodes image attachments on request (never during `localize`),
  points their links at the copies, keeps the originals unless `--trash-originals`, and reports
  every loss (alpha, lossy re-encoding, animation, metadata, bit depth) in dry runs too.
  `duplicates` groups attachments by content hash; `dedupe` rewrites references to point at one
  copy before moving the others to `.trash/`. `orphans` lists attachments nothing references and
  moves them to `.trash/` only with `--trash`. Nothing is ever deleted by `localize`.

Examples:
  vulcan assets localize --dry-run
  vulcan assets localize 'from notes where file.path starts_with \"Clippings/\"'
  vulcan assets localize --credentials wiki
  vulcan --output json assets localize
  vulcan assets dedupe --dry-run
  vulcan assets convert --to webp --from png,bmp --dry-run
  vulcan assets convert Attachments/Photos --to jpeg --quality 80 --trash-originals
  vulcan assets orphans --trash --dry-run";

const NAVIGATION_COMMAND_AFTER_HELP: &str = "\
Notes:
  A folder note with a `%% Waypoint %%` or `%% Landmark %%` trigger gets a generated table of
  contents between `%% Begin Waypoint %%` and `%% End Waypoint %%` (Waypoint plugin format).
  `plan` only reports; `reconcile` rewrites stale regions and expands triggers in one batch,
  and refuses while any selected note has malformed markers or is not a folder note.
  Configure with `[navigation]`; `vulcan config import waypoint` seeds it from Obsidian.

Examples:
  vulcan navigation plan
  vulcan navigation plan 'from notes where file.path starts_with \"Projects/\"'
  vulcan navigation reconcile --dry-run
  vulcan --output json navigation reconcile";

const NOTIFY_COMMAND_AFTER_HELP: &str = "\
Notes:
  Notifications go to the people of `[notifications.people]` in the vault config, by kind, on
  the channels their `routes` name; quiet hours and per-channel detail apply. Each sending
  device reaches its channels with `[notifications.email]` (SMTP submission, implicit TLS on
  465 or STARTTLS on 587, the password from `password_env` only) and
  `[notifications.home_assistant]` (companion-app push with buttons, an admin token from
  `token_env` only) in its daemon.toml. The daemon sends sync notices and route results from
  each device, digests, validation problems, task reminders and the hub's asks, messages and
  watched posts from the vault's `[notifications] sender` (which must hold the hub store), and
  calendar reminders from the route's owner. A Home Assistant press answers an ask as the
  person (via `home_assistant`, through the hub's own checks; Allow on a permission ask only with
  `allow_permission`), and an ask answered anywhere is cleared everywhere. `test` sends one
  sample directly, whose buttons answer only themselves; `status` shows this device's role,
  the channels, the Home Assistant websocket, hub mutes and the outbox (`--probe` also logs in
  to the SMTP server and checks the Home Assistant token and services); `unmute` ends mutes set
  with Mute thread or Mute sender. See `vulcan help notifications`.

Examples:
  vulcan notify status
  vulcan notify status --probe
  vulcan notify unmute --person eric --all --dry-run
  vulcan notify test --person eric --dry-run
  vulcan notify test --person eric --channel home_assistant --kind ask
  vulcan notify test --person eric --kind validation";

const KANBAN_COMMAND_AFTER_HELP: &str = "\
Notes:
  `kanban show` defaults to column counts; add `--cards` to include cards.
  `kanban show --include-archive` adds the parsed archive section back into the output.
  `kanban cards --status` matches a task status character, status name, or status type.
  `kanban archive` rewrites the board note, supports `--dry-run`, and honors auto-commit unless `--no-commit` is set.
  `kanban move` rewrites the board note and respects `new_card_insertion_method` for the target column.
  `kanban add` inserts a new list item using the target column's configured insertion mode.

Examples:
  vulcan kanban list
  vulcan kanban show Board
  vulcan kanban show Board --cards
  vulcan kanban show Board --include-archive
  vulcan kanban cards Board --column Todo
  vulcan kanban archive Board build-release
  vulcan kanban move Board build-release Done
  vulcan kanban add Board Todo \"Build release\"
  vulcan --output json kanban cards Board --status IN_PROGRESS";

const TAGS_COMMAND_AFTER_HELP: &str = "\
Notes:
  `tags` aggregates tags across indexed markdown notes.
  `--where` reuses the same filter syntax as `vulcan query --where`, including `file.path` and frontmatter fields.
  Use global `--fields`, `--limit`, and `--offset` to shape list output.

Examples:
  vulcan tags
  vulcan tags --count
  vulcan tags --sort name
  vulcan tags --where 'file.path starts_with \"Projects/\"'
  vulcan --output json tags --count --where 'status = active'";

const PROPERTIES_COMMAND_AFTER_HELP: &str = "\
Notes:
  `properties` reads the indexed property catalog built during scans.
  `--type` includes the observed value types for each property key.
  Use global `--fields`, `--limit`, and `--offset` to shape list output.

Examples:
  vulcan properties
  vulcan properties --count
  vulcan properties --type
  vulcan properties --count --type --sort name
  vulcan --output json properties --type";

const GRAPH_COMMAND_AFTER_HELP: &str = "\
Examples:
  vulcan graph path Home Projects/Alpha
  vulcan graph hubs --limit 10
  vulcan graph moc
  vulcan graph dead-ends
  vulcan graph stats
  vulcan graph trends --limit 5
  vulcan --output json graph stats";

const CHECKPOINT_COMMAND_AFTER_HELP: &str = "\
Notes:
  Checkpoints capture a snapshot of the cache at a point in time.
  Use `vulcan diff --since <name>` to compare a note against a checkpoint.
  Use `vulcan changes --checkpoint <name>` to see vault-wide delta since a checkpoint.

Examples:
  vulcan checkpoint create weekly
  vulcan checkpoint list
  vulcan --output json checkpoint list";

const EXPORT_COMMAND_AFTER_HELP: &str = "\
Notes:
  Profiles live under `[export.profiles.<name>]` in `.vulcan/config.toml`.
  `export profile run <name>` resolves relative profile paths from the vault root.
  `export profile create|set|delete` updates shared `.vulcan/config.toml`; `show` prints the effective merged profile.
  `markdown`, `json`, `csv`, `epub`, `zip`, `outline-zip`, and `sqlite` accept the native note query DSL or `--query-json`; omitting both exports the full vault. `outline-zip --profile <name>` reuses an Outline publication profile without requiring API fields.
  Query-capable export profiles use the same full-vault default when neither query field is configured.
  `markdown`, `json`, `epub`, and `zip` support publication-oriented content transforms such as `--exclude-callout`, `--exclude-heading`, `--exclude-frontmatter-key`, `--exclude-inline-field`, and ordered `--replace-rule` rewrites.
  Direct export flags build one implicit transform rule that applies to all exported notes.
  Profile config stores transforms as ordered `[[export.profiles.<name>.content_transforms]]` rules; `export profile rule ...` edits those rules explicitly.
  Each rule query only narrows within the profile query result; rule order matters for replacement rewrites.
  If multiple rules match one note, exclusions are unioned and replacement rules run in declaration order.
  Exported metadata, links, backlinks, inline expressions, and copied attachments are rebuilt from transformed note content before packaging.
  Text exports print to stdout by default; pass `-o/--path` to write a file instead.
  `epub --backlinks` appends indexed inlinks after each exported note chapter.
  Archive exports require `-o/--path` because they produce binary or database files.
  The search-index export is intended for client-side search tools (e.g., Pagefind, Fuse.js).
  Frontend-bundle profiles reuse one `site.profiles.<name>` publication profile and emit typed JSON fragments plus shared search/graph/preview manifests for external frontends.
  Use `--pretty` for human-readable JSON; omit for compact output suitable for piping.

Examples:
  vulcan export profile list
  vulcan export profile run team-book
  vulcan export profile serve public-bundle --port 4174
  vulcan export profile show team-book
  vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub --title 'Team Notes'
  vulcan export profile create public-bundle --format frontend-bundle -o exports/public-bundle --site-profile public
  vulcan export profile set team-book --backlinks --frontmatter
  vulcan export profile rule list team-book
  vulcan export profile rule add team-book --exclude-callout internal
  vulcan export profile rule add team-book 'from notes where file.path starts_with \"People/\"' --replace-rule regex '[A-Za-z0-9._%+-]+@example\\.com' redacted
  vulcan export profile rule update team-book 1 --exclude-callout internal --exclude-heading Scratch
  vulcan export profile rule move team-book 2 --before 1
  vulcan export json 'from notes' --exclude-callout 'secret gm' -o exports/public.json
  vulcan export json 'from notes' --replace-rule regex '[A-Za-z0-9._%+-]+@example\\.com' redacted -o exports/public.json
  vulcan export profile delete team-book --dry-run
  vulcan export markdown 'from notes where file.path matches \"^Projects/\"'
  vulcan export json 'from notes where status = done' --pretty -o exports/done.json
  vulcan export csv 'from notes where file.tags has_tag project' -o exports/projects.csv
  vulcan export graph --format dot -o exports/graph.dot
  vulcan export epub 'from notes where file.path matches \"^(Projects|People)/\"' -o exports/team.epub --title 'Team Notes' --backlinks
  vulcan export zip 'from notes where file.path matches \"^Projects/\"' -o exports/projects.zip
  vulcan export sqlite 'from notes where status = done' -o exports/done.db
  vulcan export search-index --path public/search-index.json
  vulcan export search-index --pretty > /tmp/search.json";

const CACHE_COMMAND_AFTER_HELP: &str = "\
Notes:
  `verify` exits with code 2 when cache checks fail if `--fail-on-errors` is set.
  `vacuum` should be run periodically on large vaults to reclaim SQLite free-list space.

Examples:
  vulcan cache inspect
  vulcan cache verify
  vulcan cache verify --fail-on-errors
  vulcan cache vacuum
  vulcan cache vacuum --dry-run
  vulcan --output json cache inspect";

const DOCTOR_COMMAND_AFTER_HELP: &str = "\
Checks performed:
  - Unresolved, ambiguous, and vault-escaping links (wikilinks, Markdown links, embeds)
  - Links to missing headings or block ids, and malformed subpaths
  - Notes missing from the cache that exist on disk
  - Cache entries for notes no longer on disk
  - Frontmatter parse errors and malformed YAML

Notes:
  `--fix` applies only deterministic repairs (cache pruning, rescan of missing notes).
  Ambiguous issues such as broken links are reported but never auto-repaired;
  link issues list suggested repairs to apply with `note patch` or `refactor`.
  `--group-by folder|file|target` groups link issues the way Obsidian's Broken Links
  plugin does (JSON: `link_groups`). `--path` narrows every section to a note or
  folder; `--code` and `--target` keep only link issues. Link codes: unresolved-link,
  outside-vault-link, ambiguous-link, missing-heading, missing-block,
  malformed-subpath, missing-anchor, position-out-of-range, broken-embed,
  broken-canvas-ref. In `[silverbullet]` space folders links follow SilverBullet's
  rules, and `silverbullet_links` lists, as information, the links SilverBullet and
  Obsidian resolve differently. Filters apply before
  `--fail-on-issues`.
  `--compat silverbullet` reports instead what the space folders hold that SilverBullet
  and Vulcan read differently: links, unsupported syntax, baked sections (generated
  regions), `${…}` output, `space-lua`/`space-style` blocks outside Library/, files under
  Library/, and `share.*` frontmatter; only unsupported syntax and inactive blocks count
  for `--fail-on-issues`.
  Use `--fail-on-issues` in CI pipelines to gate on vault health.

Examples:
  vulcan doctor
  vulcan doctor --fix
  vulcan doctor --dry-run --fix
  vulcan doctor --fail-on-issues
  vulcan doctor --group-by folder
  vulcan doctor --code missing-heading --code missing-block --path Projects
  vulcan doctor --compat silverbullet
  vulcan doctor --target \"Old Note\" --group-by file
  vulcan --output json doctor";

const VECTORS_COMMAND_AFTER_HELP: &str = "\
Notes:
  Vectors require an embedding provider configured under [vectors] in .vulcan/config.toml.
  `index` embeds only chunks added or changed since the last run (incremental).
  `rebuild` re-embeds everything from scratch; use when switching models.
  Use `--provider` to override the configured embedding provider for one invocation.

Examples:
  vulcan vectors index
  vulcan vectors index --dry-run
  vulcan vectors cluster --clusters 12
  vulcan vectors neighbors \"project planning\"
  vulcan vectors neighbors --note Projects/Alpha
  vulcan vectors related Projects/Alpha
  vulcan vectors duplicates --threshold 0.98
  vulcan vectors models
  vulcan --output json vectors neighbors \"planning\"";

const CHANGES_COMMAND_AFTER_HELP: &str = "\
Change categories:
  notes       Notes added, deleted, or path-changed since the baseline
  links       Outgoing wikilinks added or removed
  properties  Frontmatter property keys and values added, changed, or removed
  embeddings  Chunks that were re-embedded

Notes:
  Without `--checkpoint`, the comparison baseline is the previous completed scan.
  Use `vulcan checkpoint create <name>` before a refactor to create a named baseline.
  `vulcan diff <note>` shows line-level changes for a single note.

Examples:
  vulcan changes
  vulcan changes --checkpoint weekly
  vulcan --output json changes
  vulcan --output json changes --checkpoint pre-refactor";

const TRUST_COMMAND_AFTER_HELP: &str = "\
Notes:
  Trusted vaults may auto-load .vulcan/scripts/startup.js on CLI invocation.
  Plugin execution (Templater, QuickAdd) also checks vault trust.
  Trust is stored per vault root path in Vulcan's global config.

Examples:
  vulcan trust
  vulcan trust add
  vulcan trust revoke
  vulcan trust list";

const STATUS_COMMAND_AFTER_HELP: &str = "\
Output:
  note_count   total markdown notes indexed in the cache
  cache_bytes  SQLite cache file size in bytes
  last_scan    ISO-8601 timestamp of the most recent scan (null if never scanned)
  git_branch   current branch name (null when not a git repo)
  git_dirty    true if there are uncommitted changes

Notes:
  `vulcan status` does not run a scan — it reflects the last cached state.
  Use `vulcan scan` first if you want up-to-date counts.

Examples:
  vulcan status
  vulcan status --output json";

const EDITOR_COMMAND_AFTER_HELP: &str = "\
Neovim:
  vulcan editor nvim install writes the vulcan.nvim plugin bundled with this binary into
  Neovim's package directory (stdpath('data')/site/pack/vulcan/start/vulcan.nvim), where Neovim
  loads it without a plugin manager. Call require('vulcan').setup() from your config, or point a
  plugin manager at it: { dir = '<vulcan editor nvim path>', opts = {} } for lazy.nvim.

Vim:
  vulcan editor vim install writes vulcan.vim into ~/.vim/pack/vulcan/start/vulcan.vim (or under
  ~/.config/vim when Vim uses it). It needs Vim 9 and yegappan/lsp, and registers the server
  itself.

Emacs:
  vulcan editor emacs install writes vulcan.el into ~/.emacs.d/vulcan (or ~/.config/emacs/vulcan
  when Emacs uses that directory). It needs Emacs 29 or newer (Eglot is built in). Add the folder
  to load-path and call (vulcan-setup) from your init file; install prints the lines.

Helix:
  Helix has no plugin system, so its integration is configuration: languages.toml registers
  vulcan lsp for Markdown in vaults, and config.toml adds keybindings under `space v` that run the
  server's commands with :lsp-workspace-command. vulcan editor helix install merges them into
  ~/.config/helix in place, keeping comments and your own settings: Vulcan is added to the
  Markdown server list, and bindings you set yourself are kept (--force takes them over). It
  backs up each file before its first change and records what it wrote in .vulcan-helix.json, so
  install refreshes and uninstall removes only that. print-config prints the entries instead.

Plugins:
  Re-run install after updating Vulcan (self-update does it for unedited copies); :checkhealth
  vulcan, :Vulcan health, and M-x vulcan-health report a stale copy. Copies Vulcan did not write, or ones edited
  since, are left alone unless --force.

Examples:
  vulcan editor nvim install
  vulcan editor vim install --dry-run
  vulcan editor nvim install --dir ~/.config/nvim/pack/vulcan/start/vulcan.nvim
  vulcan editor vim status --output json
  vulcan editor emacs install
  vulcan editor helix install --dry-run
  vulcan editor helix print-config --only keys
";

const LSP_COMMAND_AFTER_HELP: &str = "\
Protocol:
  Language Server Protocol over stdin/stdout, for Neovim, Vim, Helix, Emacs, Zed, and other
  LSP clients. Start it from your editor, not interactively.

Vault:
  --root or --vault wins; otherwise the server discovers the vault from the client's workspace folder,
  like other commands do from the current directory. Workspace folders in several vaults get one
  server per vault. It never initializes a vault: without .vulcan/ it serves buffer-local
  features and warns once.

Features:
  definition, references (backlinks), hover previews, completion of links, headings, block ids,
  tags, and frontmatter keys, diagnostics (pushed for open buffers, pulled for the rest of the
  vault), document and workspace symbols, link-safe renames of notes, headings, and block ids,
  code actions (including extracting a section into a new note), task toggling, periodic notes,
  template insertion, capture, backlink code lenses, due-date inlay hints, semantic tokens, and
  evaluated query regions through vulcan/render. [editor] in .vulcan/config.toml turns optional
  features off. Unsaved buffers are an in-memory overlay; the cache is only refreshed from saved
  files.

Neovim: `vulcan editor nvim install` installs the matching vulcan.nvim plugin.

Spec: docs/specs/editor-integration.md
";

const MCP_COMMAND_AFTER_HELP: &str = "\
Protocols:
  stdio reads JSON-RPC 2.0 messages from stdin and writes them to stdout.
  http serves the same curated MCP registry over Streamable HTTP at one endpoint path.

Supported methods:
  initialize               Negotiate protocol version and report server capabilities
  tools/list               Return the curated headless MCP tool registry
  tools/call               Execute one MCP tool; results are typed structured content
  prompts/list|get         Discover and render vault prompt files
  resources/list|read      Read help docs, AGENTS.md, assistant summaries, and skill content
  resources/templates/list Enumerate parameterized help and skill resource URIs
  completion/complete      Return prompt-argument and resource-template completions

Notes:
  Start with `--vault <id>` or `--root <path>` so all tool calls operate on the correct vault.
  `--permissions <profile>` filters the exposed tool set before requests are handled.
  `--transport stdio|http` selects local subprocess stdio or networked Streamable HTTP.
  `--bind`, `--auth-token`, and `--oauth-*` flags are only used for HTTP transport.
  `mcp remote init|list|show|set|run|migrate-credentials|remove` manages device-global hosted-client instances.
  `vulcan help mcp-remotes` explains read-only setup, multi-vault hosting, consent, and recovery.
  Stop an instance before `remote set` or `remote remove`; `set --add-wiki`, `--wiki`, and `--remove-wiki` manage per-vault exposure and ceilings.
  `mcp connections list|show|rename|revoke` manages their durable consent grants; `create-token` makes a service token for a program that cannot run OAuth.
  Non-loopback HTTP binds require `--auth-token` or OAuth.
  Named remotes use IndieAuth login plus explicit Vulcan consent, audience-bound short access tokens, rotating refresh tokens, CIMD/DCR client validation, and revocable grants.
  Advanced direct local OAuth mode remains available through the long-form flags.
  External OAuth mode validates bearer tokens from an external OIDC provider such as Authentik.
  The permission profile (`--permissions`) alone decides which tools are listed: every tool it allows, nothing else.
  Interactive commands such as browse, edit, open, TUI surfaces, and nested MCP helpers are never exposed.
  Tool results always carry structured content; list tools page, and long notes return their beginning with a link to `vulcan://note/{path}`.
  Input problems come back as tool errors with a stable `error.code` and the argument at fault, so the model can correct them.

Examples:
  vulcan mcp --vault personal
  vulcan mcp --root ~/notes --permissions readonly
  vulcan mcp --root ~/notes --permissions daily-wiki-agent
  vulcan mcp --root ~/notes --request-timeout 30s
  vulcan mcp --transport http --bind 127.0.0.1:8765
  vulcan mcp remote init personal-chatgpt --public-url https://wiki.example.com/mcp --identity https://example.com/ --dry-run
  vulcan mcp remote set personal-chatgpt --add-wiki team --dry-run
  vulcan mcp remote set personal-chatgpt --wiki team --default-profile readonly
  vulcan mcp remote run personal-chatgpt
  vulcan mcp connections list --remote personal-chatgpt
  vulcan --permissions daily-wiki-agent mcp --transport http --public-url https://wiki.example.com/mcp --oauth-dcr --oauth-indieauth-me https://example.com/
  vulcan mcp --transport http --public-url https://wiki.example.com/mcp --oauth-issuer https://auth.example.com/application/o/vulcan/ --oauth-audience vulcan-mcp --oauth-allowed-email you@example.com
  vulcan mcp | jq .";

const REFACTOR_COMMAND_AFTER_HELP: &str = "\
Notes:
  All refactor subcommands support `--dry-run` to preview changes without writing files.
  Mutating refactor commands participate in auto-commit when git integration is enabled.
  Use `--no-commit` to suppress the auto-commit for a single invocation.
  Renames, `merge-tags`, `rewrite`, `link-mentions`, `link-titles`, `move`, and `folder-notes` are
  all-or-nothing: a note edited since planning refuses the whole change, a failed write restores
  the notes already written, and a crash is rolled back by the next scan, move, or refactor.
  `refactor move --stdin` reads `source<TAB>destination` pairs, checks every pair before moving,
  and applies them in order as one all-or-nothing change with one auto-commit.
  `refactor link-titles` fetches page titles for bare URLs, `[](url)` links, links labeled with
  their own URL, and leftover `[Fetching Title#…](url)` placeholders (with `--overwrite`, authored
  labels too), one request per distinct URL under
  the profile's network rules; `[link_titles]` sets exclusions, title length, concurrency,
  timeouts, and retries. Failed URLs are reported and their links left as written.

Examples:
  vulcan refactor rename-heading Projects/Alpha \"## Status\" \"## Current Status\" --dry-run
  vulcan refactor rename-property status project_status --dry-run
  vulcan refactor merge-tags \"#wip\" \"#in-progress\" --dry-run
  vulcan refactor move Projects/Alpha.md Archive/Alpha.md --dry-run
  printf 'Inbox/a.md\\tArchive/a.md\\n' | vulcan refactor move --stdin
  vulcan refactor split-note Rulebook.md --from-level 2 --through-level 3 --dry-run
  vulcan refactor rewrite --where 'status = draft' --find TODO --replace DONE
  vulcan refactor link-mentions Projects/Alpha --dry-run
  vulcan refactor link-titles 'from notes where file.folder = \"Reading\"' --dry-run";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum ColorMode {
    /// Use color when stdout is a TTY and `NO_COLOR` is not set (default)
    #[default]
    Auto,
    /// Always emit ANSI color codes
    Always,
    /// Never emit ANSI color codes
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Human,
    Markdown,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormat {
    Csv,
    Jsonl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum OutlineBlockReferencePolicyArg {
    /// Reject Obsidian block-reference links (backward-compatible default)
    #[default]
    Error,
    /// Preserve each visible link label as plain text in the exported document
    PlainText,
    /// Preserve the visible label and authored destination as annotated text
    AnnotatedText,
    /// Render each unsupported link with the configured JavaScript transform
    Custom,
}

/// What a SilverBullet space export does with one kind of executable or
/// generated content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum GeneratedContentPolicyArg {
    /// Keep the source as written
    #[default]
    Preserve,
    /// Replace the source with its evaluated result, marked as a projection
    Evaluate,
    /// Remove the source
    Strip,
    /// Refuse the export
    Error,
}

/// What a SilverBullet space export does with SilverBullet's own runtime
/// content, which Vulcan never runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum SpaceRuntimePolicyArg {
    /// Keep the source as written
    #[default]
    Preserve,
    /// Remove the source
    Strip,
    /// Refuse the export
    Error,
}

/// What a SilverBullet space export does with links to notes it leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum SpaceExcludedTargetPolicyArg {
    /// Refuse the export
    #[default]
    Error,
    /// Replace the link with its label as plain text; embeds are dropped
    PlainText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum OutlineExcludedTargetPolicyArg {
    /// Reject links to notes outside the publication query (backward-compatible default)
    #[default]
    Error,
    /// Preserve each visible link label as plain text in the exported document
    PlainText,
    /// Preserve the visible label and authored destination as annotated text
    AnnotatedText,
    /// Render each excluded link with the configured JavaScript transform
    Custom,
    /// Publish neither the target's title nor its path; embeds are dropped
    Redact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RefreshMode {
    Off,
    Blocking,
    Background,
}

/// Where routable reads run (Roadmap 10.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RouteMode {
    /// Run against the vault's cache in this process.
    Direct,
    /// Ask the running daemon; fail when it cannot answer.
    Daemon,
    /// Ask the running daemon when it hosts the vault; otherwise run directly.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TagSortArg {
    Count,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PropertySortArg {
    Count,
    Name,
}

#[derive(Debug, Clone, PartialEq, Eq, Args, Default)]
pub struct ExportArgs {
    #[arg(
        long,
        value_enum,
        requires = "export_path",
        help = "Write query rows to a CSV or JSONL file"
    )]
    pub export: Option<ExportFormat>,

    #[arg(
        long = "export-path",
        requires = "export",
        help = "Destination file for CSV or JSONL exports"
    )]
    pub export_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum BasesCommand {
    #[command(about = "Evaluate a .base file against the indexed vault state")]
    Eval {
        #[arg(help = "Vault-relative path to the .base file to evaluate")]
        file: String,
        #[arg(
            long,
            help = "Report each view's note plan: candidates, decisions, hydration, timings"
        )]
        explain: bool,
        #[arg(
            long,
            help = "Worldbuilding collections: the time the rows' `wb` answers are for, in the reference timeline's notation, a number or a time value as JSON (default: the timeline's present)"
        )]
        at: Option<String>,
        #[arg(
            long,
            help = "Worldbuilding collections: the reference timeline, a timeline note or a model note on one (default: the base's this note, else the universe's default_timeline)"
        )]
        timeline: Option<String>,
        #[arg(
            long,
            help = "Worldbuilding collections: the players' view; only player-visible notes (spec 8.1, 8.4) and the files they reference become rows (default when the permission profile cannot read every GM note)"
        )]
        players: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Create a note from the first Bases view context")]
    Create {
        #[arg(help = "Vault-relative path to the .base file")]
        file: String,
        #[arg(long, help = "Optional note title; defaults to Untitled")]
        title: Option<String>,
        #[arg(long, help = "Preview the derived path, properties, and template")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Open an interactive TUI for a .base file")]
    Tui {
        #[arg(help = "Vault-relative path to the .base file to inspect")]
        file: String,
    },
    #[command(about = "Add a new view to a .base file")]
    ViewAdd {
        #[arg(help = "Vault-relative path to the .base file")]
        file: String,
        #[arg(help = "Name for the new view")]
        name: String,
        #[arg(long = "filter", help = "Filter expression; repeatable")]
        filters: Vec<String>,
        #[arg(long, help = "Column key to show; repeatable (sets column order)")]
        column: Vec<String>,
        #[arg(long, help = "Property key to sort by")]
        sort: Option<String>,
        #[arg(long, help = "Sort descending instead of ascending")]
        sort_desc: bool,
        #[arg(long, help = "Property key to group rows by")]
        group_by: Option<String>,
        #[arg(long, help = "Group descending instead of ascending")]
        group_desc: bool,
        #[arg(
            long = "type",
            default_value = "table",
            help = "View type, such as table, cards, or a plugin's (chart-bar, chart)"
        )]
        view_type: String,
        #[arg(
            long = "set",
            value_name = "KEY=VALUE",
            help = "Set a plugin option on the view, read as YAML (x=note.status, y=[file.name], aggregate:file.name=Count); repeatable"
        )]
        options: Vec<String>,
        #[arg(long, help = "Preview the view without writing changes")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Delete a view from a .base file")]
    ViewDelete {
        #[arg(help = "Vault-relative path to the .base file")]
        file: String,
        #[arg(help = "Name of the view to delete")]
        name: String,
        #[arg(long, help = "Preview without writing changes")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename a view in a .base file")]
    ViewRename {
        #[arg(help = "Vault-relative path to the .base file")]
        file: String,
        #[arg(help = "Current view name")]
        old_name: String,
        #[arg(help = "Replacement view name")]
        new_name: String,
        #[arg(long, help = "Preview without writing changes")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Edit a view in a .base file")]
    ViewEdit {
        #[arg(help = "Vault-relative path to the .base file")]
        file: String,
        #[arg(help = "Name of the view to edit")]
        name: String,
        #[arg(long = "add-filter", help = "Append a filter expression")]
        add_filters: Vec<String>,
        #[arg(long = "remove-filter", help = "Remove a filter expression")]
        remove_filters: Vec<String>,
        #[arg(long, help = "Set column order (repeatable)")]
        column: Vec<String>,
        #[arg(long, help = "Set the sort property (empty string to clear)")]
        sort: Option<String>,
        #[arg(long, help = "Set sort direction to descending")]
        sort_desc: bool,
        #[arg(long, help = "Set group-by property (empty string to clear)")]
        group_by: Option<String>,
        #[arg(long, help = "Set group-by direction to descending")]
        group_desc: bool,
        #[arg(long = "type", help = "Change the view type")]
        view_type: Option<String>,
        #[arg(
            long = "set",
            value_name = "KEY=VALUE",
            help = "Set a plugin option on the view, read as YAML (x=note.status, y=[file.name], aggregate:file.name=Count); repeatable"
        )]
        options: Vec<String>,
        #[arg(
            long = "unset",
            value_name = "KEY",
            help = "Remove a plugin option from the view; repeatable"
        )]
        unset: Vec<String>,
        #[arg(long, help = "Preview changes without writing")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SearchMode {
    Keyword,
    Hybrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SearchSortArg {
    Relevance,
    PathAsc,
    PathDesc,
    ModifiedNewest,
    ModifiedOldest,
    CreatedNewest,
    CreatedOldest,
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum VectorQueueCommand {
    #[command(about = "Report pending vector indexing work")]
    Status,
    #[command(about = "Run the pending vector indexing queue")]
    Run {
        #[arg(long, help = "Report the pending queue without embedding chunks")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum VectorsCommand {
    #[command(about = "Embed pending chunks and update the vector index")]
    Index {
        #[arg(long, help = "Report pending vector work without writing embeddings")]
        dry_run: bool,
    },
    #[command(about = "Repair stale, missing, or mismatched vector rows")]
    Repair {
        #[arg(
            long,
            help = "Report the repair scope without mutating the vector index"
        )]
        dry_run: bool,
    },
    #[command(about = "Rebuild the vector index from scratch")]
    Rebuild {
        #[arg(
            long,
            help = "Report the rebuild scope without mutating the vector index"
        )]
        dry_run: bool,
    },
    #[command(about = "Inspect or run the explicit vector indexing queue")]
    Queue {
        #[command(subcommand)]
        command: VectorQueueCommand,
    },
    #[command(about = "Find nearest indexed chunks for text or a note")]
    Neighbors {
        #[arg(help = "Ad hoc text query to embed and search")]
        query: Option<String>,
        #[arg(long, help = "Existing note identifier to use as the similarity query")]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Cluster indexed vectors into topical groups")]
    Cluster {
        #[arg(long, default_value_t = 8, help = "Requested cluster count")]
        clusters: usize,
        #[arg(long, help = "Report cluster assignments without persisting them")]
        dry_run: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Recommend semantically related notes for one note")]
    Related {
        #[arg(
            help = "Note path, filename, or alias to use as the seed note; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Report highly similar chunk pairs from the vector index")]
    Duplicates {
        #[arg(
            long,
            default_value_t = 0.95,
            help = "Minimum cosine similarity threshold for duplicate candidates"
        )]
        threshold: f32,
        #[arg(
            long,
            default_value_t = 50,
            help = "Maximum number of duplicate pairs to report"
        )]
        limit: usize,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "List all stored embedding models in the vector index")]
    Models {
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Drop a stored embedding model and its vectors")]
    DropModel {
        #[arg(help = "Cache key of the model to drop (see `vectors models`)")]
        key: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum RepairCommand {
    #[command(about = "Rebuild the full-text search index from cached chunks")]
    Fts {
        #[arg(long, help = "Report the repair scope without mutating the cache")]
        dry_run: bool,
    },
    #[command(about = "Inspect or resolve a pending ordinary Markdown write journal")]
    OrdinaryWrite {
        #[command(subcommand)]
        command: OrdinaryWriteRepairCommand,
    },
    #[command(about = "Inspect, recover, or retire an interrupted mdbase write transaction")]
    MdbaseWrite {
        #[command(subcommand)]
        command: MdbaseWriteRepairCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum MdbaseWriteRepairCommand {
    #[command(
        about = "Show the pending transaction and how each path compares to its journaled versions"
    )]
    Status,
    #[command(
        about = "Roll the pending transaction back or forward as its journal decides, then refresh derived state"
    )]
    Recover {
        #[arg(long, help = "Inspect the pending transaction without recovering it")]
        dry_run: bool,
    },
    #[command(
        about = "Retire a transaction that recovery cannot complete, keeping the current files"
    )]
    AcceptCurrent {
        #[arg(help = "Transaction ID shown by mdbase-write status")]
        transaction_id: String,
        #[arg(long, help = "Review token shown by mdbase-write status")]
        review_token: String,
        #[arg(long, help = "Confirm that every affected file was manually reviewed")]
        confirm: bool,
        #[arg(long, help = "Check the review token without retiring the journal")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum OrdinaryWriteRepairCommand {
    #[command(about = "Inspect a pending journal and compare its planned and current bytes")]
    Status,
    #[command(about = "Roll a recoverable journal forward and refresh the vault index")]
    RollForward {
        #[arg(long, help = "Inspect the pending batch without mutating it")]
        dry_run: bool,
    },
    #[command(about = "Retire a conflicted journal after manually reconciling its files")]
    AcceptCurrent {
        #[arg(help = "Transaction ID shown by ordinary-write status")]
        transaction_id: String,
        #[arg(long, help = "Review token shown by ordinary-write status")]
        review_token: String,
        #[arg(long, help = "Confirm that every affected file was manually reviewed")]
        confirm: bool,
        #[arg(long, help = "Check the review token without retiring the journal")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum IndexCommand {
    #[command(about = "Initialize .vulcan/ state for a vault")]
    Init(InitArgs),
    #[command(about = "Scan the vault and update the cache")]
    Scan {
        #[arg(long, help = "Force a full scan instead of incremental reconciliation")]
        full: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rebuild the cache from disk")]
    Rebuild {
        #[arg(long, help = "Report rebuild scope without mutating the cache")]
        dry_run: bool,
    },
    #[command(about = "Repair derived indexes and cache structures")]
    Repair {
        #[command(subcommand)]
        command: RepairCommand,
    },
    #[command(
        about = "Watch filesystem changes, run configured creation triggers, and refresh the cache"
    )]
    Watch {
        #[arg(
            long,
            default_value_t = 250,
            help = "Event coalescing window in milliseconds"
        )]
        debounce_ms: u64,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Serve local cache-backed HTTP APIs for repeated queries")]
    Serve {
        #[arg(
            long,
            default_value = "127.0.0.1:3210",
            help = "Bind address for the local HTTP server"
        )]
        bind: String,
        #[arg(long, help = "Disable the background watcher refresh loop")]
        no_watch: bool,
        #[arg(
            long,
            default_value_t = 250,
            help = "Watcher debounce window in milliseconds when serve watch mode is enabled"
        )]
        debounce_ms: u64,
        #[arg(
            long,
            help = "Optional shared secret required in the X-Vulcan-Token header"
        )]
        auth_token: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum GraphCommand {
    #[command(about = "Find the shortest resolved-link path between two notes")]
    Path {
        #[arg(
            help = "Starting note path, filename, or alias; omit in a TTY session to pick interactively"
        )]
        from: Option<String>,
        #[arg(
            help = "Destination note path, filename, or alias; omit in a TTY session to pick interactively"
        )]
        to: Option<String>,
    },
    #[command(about = "List notes with the highest combined link degree")]
    Hubs {
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Report candidate map-of-content style notes")]
    Moc {
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "List notes without outbound resolved note links")]
    DeadEnds {
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Report weakly connected components of the note graph")]
    Components {
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Detect dense communities in the note graph")]
    Communities {
        #[arg(long, help = "Show one community by id")]
        community: Option<usize>,
        #[arg(long, help = "List orphan notes with closest community hints")]
        orphans: bool,
        #[arg(long, help = "List notes that bridge communities")]
        bridges: bool,
        #[arg(long, help = "Compute communities without persisting graph_clusters")]
        dry_run: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Summarize note-graph and vault analytics")]
    Stats {
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Show note-count, orphan, stale, and link trends over saved scans")]
    Trends {
        #[arg(
            long,
            default_value_t = 10,
            help = "Maximum number of checkpoints to include"
        )]
        limit: usize,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "List typed edges between notes and remote objects (bindings and route state)",
        long_about = "List the binding projection: every relationship between a note and a remote object, \
from `vulcan.bindings` frontmatter, connector properties such as HedgeSync's, and the routes' \
durable state (Outline mappings, pulled and pushed pages). Each edge is typed (published_to, \
imported_from, mirrors, references, proxies) and carries the authored value beside its parsed and \
resolved forms and any issue codes (multiply-bound, conflicting-binding, unbound-remote, \
stale-binding, pending-conflict, ...). Running it refreshes the stored projection that \
`file.bindings` reads."
    )]
    Bindings {
        #[arg(
            value_name = "ROUTE",
            help = "Only edges on this integration route (or Outline publish profile)"
        )]
        binding_route: Option<String>,
        #[arg(long, help = "Only edges of this note (path, filename, or alias)")]
        note: Option<String>,
        #[arg(
            long,
            help = "Only edges of this kind: published_to, imported_from, mirrors, references, proxies (or the relation name)"
        )]
        edge: Option<String>,
        #[arg(
            long,
            help = "Only edges from this origin: frontmatter, property, route_state"
        )]
        origin: Option<String>,
        #[arg(long, help = "Only edges with this issue code, such as multiply-bound")]
        issue: Option<String>,
        #[arg(long, help = "Only edges with any issue")]
        issues: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "List typed relationships between notes (registry types on links)",
        long_about = "List the typed relationships notes declare with the `[relationships]` registry: \
`@type` annotations in wikilink aliases (`[[ADR 1|@supersedes ADR 1]]`) and links in frontmatter \
properties named after a type (`supersedes: [\"[[ADR 1]]\"]`). Each edge carries its type, origin \
(alias or frontmatter), the link as written, and its resolved target. The edges are derived from the \
index and the registry when the command runs; the untyped link graph is unchanged. Filter by type, \
source note, target note, or origin, and group by type, source, or target. Migrating from \
Obsidian's Wikilink Types plugin: its annotations and frontmatter properties are read as they are, \
and `vulcan config import wikilink-types` copies its type list into the registry."
    )]
    Relationships {
        #[arg(
            long = "type",
            value_name = "TYPE",
            help = "Only edges of this registry type"
        )]
        relationship_type: Option<String>,
        #[arg(long, help = "Only edges from this note (path, filename, or alias)")]
        note: Option<String>,
        #[arg(long, help = "Only edges to this note (path, filename, or alias)")]
        target: Option<String>,
        #[arg(long, help = "Only edges from this origin: alias, frontmatter")]
        origin: Option<String>,
        #[arg(
            long,
            value_name = "KEY",
            help = "List groups of edges by type, source, or target instead of edges"
        )]
        group_by: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Export the resolved link graph for visualization in external tools")]
    Export {
        #[arg(
            long,
            value_enum,
            default_value_t = GraphExportFormat::Json,
            help = "Output format: json ({nodes,edges}), dot (Graphviz), or graphml (XML)"
        )]
        format: GraphExportFormat,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GraphExportFormat {
    #[value(name = "json")]
    Json,
    #[value(name = "dot")]
    Dot,
    #[value(name = "graphml")]
    Graphml,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum EpubTocStyle {
    #[default]
    #[value(name = "tree")]
    Tree,
    #[value(name = "flat")]
    Flat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportProfileFormatArg {
    #[value(name = "markdown")]
    Markdown,
    #[value(name = "json")]
    Json,
    #[value(name = "csv")]
    Csv,
    #[value(name = "graph")]
    Graph,
    #[value(name = "epub")]
    Epub,
    #[value(name = "zip")]
    Zip,
    #[value(name = "sqlite")]
    Sqlite,
    #[value(name = "search-index")]
    SearchIndex,
    #[value(name = "frontend-bundle")]
    FrontendBundle,
    #[value(name = "silverbullet-space")]
    SilverbulletSpace,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ExportProfileCommand {
    #[command(about = "List configured export profiles")]
    List,
    #[command(about = "Run a named export profile from config")]
    Run {
        #[arg(help = "Export profile name from [export.profiles.<name>]")]
        name: String,
    },
    #[command(about = "Watch a frontend-bundle export profile and expose live-reload events")]
    Serve {
        #[arg(help = "Export profile name from [export.profiles.<name>]")]
        name: String,
        #[arg(
            long,
            default_value_t = 4174,
            help = "Loopback port for bundle live-reload JSON and SSE endpoints"
        )]
        port: u16,
        #[arg(
            long,
            default_value_t = 100,
            help = "Watcher debounce window in milliseconds"
        )]
        debounce_ms: u64,
    },
    #[command(about = "Show the effective config for one export profile")]
    Show {
        #[arg(help = "Export profile name from [export.profiles.<name>]")]
        name: String,
    },
    #[command(about = "Create or replace an export profile in shared .vulcan/config.toml")]
    Create {
        #[arg(help = "Export profile name")]
        name: String,
        #[arg(long, value_enum, help = "Export format to run for this profile")]
        format: ExportProfileFormatArg,
        #[arg(
            help = "Native note query DSL string; omit with --query-json",
            conflicts_with_all = ["query_json", "selection_json"]
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query",
            conflicts_with_all = ["query", "selection_json"]
        )]
        query_json: Option<String>,
        #[arg(
            long = "selection-json",
            help = "Additive selection plan JSON; mutually exclusive with query/query-json",
            conflicts_with_all = ["query", "query_json"]
        )]
        selection_json: Option<String>,
        #[arg(
            short = 'o',
            long = "path",
            help = "Destination file path stored in the profile"
        )]
        path: PathBuf,
        #[arg(
            long = "site-profile",
            help = "Site profile name reused by frontend-bundle publication profiles"
        )]
        site_profile: Option<String>,
        #[arg(long, help = "Optional heading or book title stored in the profile")]
        title: Option<String>,
        #[arg(
            long,
            help = "Optional EPUB author/creator metadata stored in the profile"
        )]
        author: Option<String>,
        #[arg(long, value_enum, help = "EPUB table of contents style")]
        toc: Option<EpubTocStyle>,
        #[arg(long, help = "Enable EPUB backlinks in the stored profile")]
        backlinks: bool,
        #[arg(long, help = "Include EPUB frontmatter panels in the stored profile")]
        frontmatter: bool,
        #[arg(long, help = "Pretty-print JSON or search-index profile output")]
        pretty: bool,
        #[arg(long, value_enum, help = "Graph export format stored in the profile")]
        graph_format: Option<GraphExportFormat>,
        #[arg(long, help = "Replace an existing profile with the same name")]
        replace: bool,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
    #[command(about = "Update profile-wide export settings in shared .vulcan/config.toml")]
    Set {
        #[arg(help = "Export profile name")]
        name: String,
        #[arg(long, value_enum, help = "Export format to store for this profile")]
        format: Option<ExportProfileFormatArg>,
        #[arg(
            help = "Native note query DSL string; omit with --query-json",
            conflicts_with_all = ["query_json", "selection_json", "clear_query"]
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query",
            conflicts_with_all = ["query", "selection_json", "clear_query"]
        )]
        query_json: Option<String>,
        #[arg(
            long = "selection-json",
            help = "Store an additive selection plan from JSON",
            conflicts_with_all = ["query", "query_json", "clear_selection"]
        )]
        selection_json: Option<String>,
        #[arg(long, help = "Clear any stored query or query_json")]
        clear_query: bool,
        #[arg(long, help = "Clear any stored additive selection plan")]
        clear_selection: bool,
        #[arg(
            short = 'o',
            long = "path",
            help = "Destination file path stored in the profile",
            conflicts_with = "clear_path"
        )]
        path: Option<PathBuf>,
        #[arg(long, help = "Clear any stored destination path")]
        clear_path: bool,
        #[arg(
            long = "site-profile",
            help = "Site profile name reused by frontend-bundle publication profiles",
            conflicts_with = "clear_site_profile"
        )]
        site_profile: Option<String>,
        #[arg(long, help = "Clear any stored frontend-bundle site profile")]
        clear_site_profile: bool,
        #[arg(
            long,
            help = "Optional heading or book title stored in the profile",
            conflicts_with = "clear_title"
        )]
        title: Option<String>,
        #[arg(long, help = "Clear any stored title")]
        clear_title: bool,
        #[arg(
            long,
            help = "Optional EPUB author/creator metadata stored in the profile",
            conflicts_with = "clear_author"
        )]
        author: Option<String>,
        #[arg(long, help = "Clear any stored author")]
        clear_author: bool,
        #[arg(
            long,
            value_enum,
            help = "EPUB table of contents style",
            conflicts_with = "clear_toc"
        )]
        toc: Option<EpubTocStyle>,
        #[arg(long, help = "Clear any stored EPUB table of contents style")]
        clear_toc: bool,
        #[arg(
            long,
            help = "Enable EPUB backlinks in the stored profile",
            conflicts_with = "no_backlinks"
        )]
        backlinks: bool,
        #[arg(
            long = "no-backlinks",
            help = "Remove any stored EPUB backlinks setting"
        )]
        no_backlinks: bool,
        #[arg(
            long,
            help = "Include EPUB frontmatter panels in the stored profile",
            conflicts_with = "no_frontmatter"
        )]
        frontmatter: bool,
        #[arg(
            long = "no-frontmatter",
            help = "Remove any stored EPUB frontmatter panel setting"
        )]
        no_frontmatter: bool,
        #[arg(
            long,
            help = "Pretty-print JSON or search-index profile output",
            conflicts_with = "no_pretty"
        )]
        pretty: bool,
        #[arg(long = "no-pretty", help = "Remove any stored pretty-print setting")]
        no_pretty: bool,
        #[arg(
            long,
            value_enum,
            help = "Graph export format stored in the profile",
            conflicts_with = "clear_graph_format"
        )]
        graph_format: Option<GraphExportFormat>,
        #[arg(long, help = "Clear any stored graph export format")]
        clear_graph_format: bool,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
    #[command(about = "Delete an export profile from .vulcan/config.toml")]
    Delete {
        #[arg(help = "Export profile name")]
        name: String,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
    #[command(
        about = "List or edit ordered content transform rules in shared .vulcan/config.toml"
    )]
    Rule {
        #[command(subcommand)]
        command: ExportProfileRuleCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ExportProfileRuleCommand {
    #[command(about = "List content transform rules for one export profile")]
    List {
        #[arg(help = "Export profile name")]
        profile: String,
    },
    #[command(about = "Add one content transform rule to an export profile")]
    Add {
        #[arg(help = "Export profile name")]
        profile: String,
        #[arg(
            long,
            help = "Insert before this 1-based rule index; omit to append at the end"
        )]
        before: Option<usize>,
        #[arg(
            help = "Native note query DSL string for this rule; omit with --query-json",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload for this rule; mutually exclusive with the positional query",
            conflicts_with = "query"
        )]
        query_json: Option<String>,
        #[command(flatten)]
        transforms: Box<ExportTransformArgs>,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
    #[command(about = "Replace one content transform rule in an export profile")]
    Update {
        #[arg(help = "Export profile name")]
        profile: String,
        #[arg(help = "1-based rule index to replace")]
        index: usize,
        #[arg(
            help = "Native note query DSL string for this rule; omit with --query-json",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload for this rule; mutually exclusive with the positional query",
            conflicts_with = "query"
        )]
        query_json: Option<String>,
        #[command(flatten)]
        transforms: Box<ExportTransformArgs>,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
    #[command(about = "Delete one content transform rule from an export profile")]
    Delete {
        #[arg(help = "Export profile name")]
        profile: String,
        #[arg(help = "1-based rule index to delete")]
        index: usize,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
    #[command(about = "Move one content transform rule to a new position")]
    Move {
        #[arg(help = "Export profile name")]
        profile: String,
        #[arg(help = "1-based rule index to move")]
        index: usize,
        #[arg(
            long,
            help = "Move before this 1-based rule index",
            conflicts_with_all = ["after", "last"]
        )]
        before: Option<usize>,
        #[arg(
            long,
            help = "Move after this 1-based rule index",
            conflicts_with_all = ["before", "last"]
        )]
        after: Option<usize>,
        #[arg(
            long,
            help = "Move the rule to the last position",
            conflicts_with_all = ["before", "after"]
        )]
        last: bool,
        #[arg(long, help = "Preview the config change without writing the file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit for this config mutation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CacheCommand {
    #[command(about = "Inspect cache sizes and row counts")]
    Inspect,
    #[command(about = "Verify cache invariants against derived indexes")]
    Verify {
        #[arg(long, help = "Return exit code 2 when one or more cache checks fail")]
        fail_on_errors: bool,
    },
    #[command(about = "Run SQLite VACUUM on the cache database")]
    Vacuum {
        #[arg(long, help = "Report the vacuum scope without mutating the cache")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DataTemplateCommand {
    #[command(
        about = "Render a data template over JSON data and print the Markdown",
        long_about = "Renders a data template (written in the Knap language) over JSON data and prints the Markdown. TEMPLATE is a vault path, a file path, or a name in the `[data_templates] folder` (with or without `.knap.md`, `.knap`, or `.md`). The data is a JSON object whose keys are the template's variables, read from --data FILE or `--data -` (stdin); without --data the template renders with no variables. Rendering is pure: it reads only the template and the data, under the `[data_templates]` limits. `--output json` gives the report (language, language_commit, output, errors with code, message, line, and column, and warnings). Exits non-zero when the render reports an error.",
        after_help = DATA_TEMPLATE_COMMAND_AFTER_HELP
    )]
    Render {
        #[arg(help = "Template path or name in the [data_templates] folder")]
        template: String,
        #[arg(
            long,
            value_name = "FILE|-",
            help = "JSON data file, or `-` to read it from stdin"
        )]
        data: Option<String>,
    },
    #[command(
        about = "Parse a data template and validate its filters without rendering",
        long_about = "Parses a data template and validates its filters without rendering it: parse errors, else unknown filters and invalid literal filter arguments, with the codes of the render report. Exits non-zero when it finds an error."
    )]
    Check {
        #[arg(help = "Template path or name in the [data_templates] folder")]
        template: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WbCommand {
    #[command(
        about = "Check worldbuilding notes against the model's rules",
        long_about = "Runs the worldbuilding model's rule layer (the spec repository's shared validator) over every note whose type carries x-worldbuilding: null normalisation, the type schema, then the rules, with the codes of spec/diagnostics.md. Exits non-zero when an error is found."
    )]
    Check {
        #[arg(help = "Report only this collection-relative note's diagnostics")]
        path: Option<String>,
        #[arg(
            long,
            help = "Also check the commits after this revision (e.g. HEAD~1): agent writes that raise canon or add uncited items, and codes changed after table canon"
        )]
        since: Option<String>,
    },
    #[command(
        about = "Explain an answer of the worldbuilding model with its sources",
        long_about = "Answers whether a note's entity exists, the value of a field, where it is, or its outlines in a frame at a time, and says why: the items and notes the answer comes from, claims beside it, suggestions from SL notes the view does not apply, warnings, and a trace of every item considered (the spec's explain, algorithms A.9). An SL note stands for its subject. Only notes the permission profile may read are loaded."
    )]
    Explain {
        #[arg(help = "Collection-relative path or note name")]
        note: String,
        #[arg(
            long,
            help = "The time: text in the timeline's notation (\"500 n. A.\"), a number on its axis, or a JSON time value"
        )]
        at: String,
        #[arg(
            long,
            default_value = "exists",
            value_parser = ["exists", "value", "position", "shape"],
            help = "The question: exists, value (of --field), position, or shape (outlines in --frame)"
        )]
        op: String,
        #[arg(
            long,
            help = "The frame or map a shape question asks about, a note name"
        )]
        frame: Option<String>,
        #[arg(long, help = "The field `value` reads (default: status)")]
        field: Option<String>,
        #[arg(long, help = "Answer in this branch of a branching timeline")]
        branch: Option<String>,
        #[arg(
            long,
            help = "The players' view: no SL notes, no GM-only correlations (default: the GM's view, or the players' when the permission profile cannot read every GM note)"
        )]
        players: bool,
        #[arg(
            long,
            value_parser = ["idea", "personal", "table"],
            help = "Ignore notes below this canon (default: personal for the GM, idea for players)"
        )]
        canon_floor: Option<String>,
        #[arg(
            long,
            help = "Label language for the text output, e.g. de or en (default: the universe's content_lang, else en)"
        )]
        lang: Option<String>,
        #[arg(
            long,
            help = "Answer for a prepared or triggered subject's plan instead of hiding it (GM view only; ignored with --players)"
        )]
        prepared: bool,
    },
    #[command(
        about = "Write the derived sort number of era and relative time values",
        long_about = "Writes `sort_derived` (the value's resolved core on its own timeline, spec 5.4) on every era and relative time value where it is missing or differs, so Bases tables can sort them; `wb check` warns `time.staleSortDerived` until then. Only the top-level keys holding a refreshed value are rewritten, nothing else is added, and each note is written through the mdbase transaction. Refuses when the permission profile cannot read every GM note."
    )]
    Refresh {
        #[arg(help = "Refresh only this collection-relative note")]
        path: Option<String>,
        #[arg(long, help = "Report the values without writing them")]
        dry_run: bool,
        #[arg(long, help = "Do not auto-commit the written notes")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum MdbaseCommand {
    #[command(about = "Inspect collection discovery and registry health")]
    Status,
    #[command(about = "List portable mdbase type definitions")]
    Types,
    #[command(about = "List portable data contracts and implementations")]
    Contracts,
    #[command(about = "Validate all readable records or one collection-relative path")]
    Validate {
        #[arg(help = "Optional collection-relative record path")]
        path: Option<String>,
    },
    #[command(about = "Read one complete mdbase record without changing the collection")]
    Read {
        #[arg(help = "Collection-relative record path")]
        path: String,
        #[arg(
            long,
            help = "Include the exact source document in addition to parsed fields"
        )]
        source: bool,
        #[arg(
            long,
            conflicts_with = "source",
            help = "Return only metadata (no body, links, or tags), answered from the record cache when it is current"
        )]
        metadata: bool,
    },
    #[command(about = "Execute a canonical mdbase CEL query")]
    Query {
        #[arg(
            value_name = "QUERY",
            required_unless_present = "file",
            conflicts_with = "file",
            help = "Inline canonical query as YAML or JSON"
        )]
        query: Option<String>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Read the canonical query from a YAML or JSON file"
        )]
        file: Option<PathBuf>,
    },
    #[command(
        about = "Report the effective schema of a record matched by these types: fields, required rules, defaults, generated and editable fields, conflicts, and revisions"
    )]
    Schema {
        #[arg(
            value_name = "TYPE",
            required = true,
            help = "Matched type names, in composition order"
        )]
        types: Vec<String>,
    },
    #[command(
        about = "Patch one record's persisted frontmatter, checked against the revision you read"
    )]
    Patch {
        #[arg(help = "Collection-relative record path")]
        path: String,
        #[arg(
            long,
            required = true,
            help = "Revision from `mdbase read`; fails with concurrent_modification if the record changed"
        )]
        if_revision: String,
        #[arg(
            long = "set",
            value_name = "KEY=VALUE",
            help = "Set a field; VALUE is parsed as YAML (`priority=3`, `tags=[a, b]`). Repeatable"
        )]
        set: Vec<String>,
        #[arg(
            long = "unset",
            value_name = "KEY",
            help = "Remove a field. Repeatable"
        )]
        unset: Vec<String>,
        #[arg(long, help = "Validate and plan without writing")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "List saved-view records and their named views")]
    Views,
    #[command(about = "Execute a named view from a saved-view record")]
    View {
        #[arg(
            value_name = "SOURCE",
            help = "View record path or stable view-record ID"
        )]
        source: String,
        #[arg(value_name = "VIEW", help = "Named-view ID within the record")]
        view: String,
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with = "no_context",
            help = "Bind `this` to this collection-relative record"
        )]
        context: Option<String>,
        #[arg(
            long,
            help = "Bind `this` to null, overriding the view's on_missing policy"
        )]
        no_context: bool,
        #[arg(long, help = "Override the named view's limit")]
        limit: Option<usize>,
        #[arg(long, help = "Override the named view's offset")]
        offset: Option<usize>,
        #[arg(
            long,
            value_name = "IANA_ZONE",
            help = "Evaluate today() and other calendar functions in this timezone"
        )]
        timezone: Option<String>,
    },
    #[command(
        name = "view-source",
        about = "Read, create, update, or delete a complete saved-view source document"
    )]
    ViewSource {
        #[command(subcommand)]
        command: MdbaseViewSourceCommand,
    },
    #[command(about = "Run pinned v0.3 conformance fixtures and emit evidence")]
    Conformance {
        #[arg(
            long,
            help = "Emit a canonical verified claim; withheld unless every required fixture passes"
        )]
        claim: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum MdbaseViewSourceCommand {
    #[command(about = "Print a view record's exact source and revision")]
    Read {
        #[arg(help = "Collection-relative view record path")]
        path: String,
    },
    #[command(about = "Create a view record from a complete document; never replaces a file")]
    Create {
        #[arg(
            long,
            value_name = "PATH",
            help = "Target path; defaults to views/<id>.md"
        )]
        path: Option<String>,
        #[arg(
            long,
            value_name = "FILE",
            help = "Read the complete document from this file"
        )]
        file: PathBuf,
        #[arg(long, help = "Validate and authorize without writing")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Replace a view record with a complete, valid document")]
    Update {
        #[arg(help = "Collection-relative view record path")]
        path: String,
        #[arg(
            long,
            value_name = "FILE",
            help = "Read the complete document from this file"
        )]
        file: PathBuf,
        #[arg(
            long,
            help = "Fail with concurrent_modification unless the source has this revision"
        )]
        if_revision: Option<String>,
        #[arg(long, help = "Validate and authorize without writing")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Delete a view record")]
    Delete {
        #[arg(help = "Collection-relative view record path")]
        path: String,
        #[arg(
            long,
            help = "Fail with concurrent_modification unless the source has this revision"
        )]
        if_revision: Option<String>,
        #[arg(long, help = "Validate and authorize without deleting")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SuggestCommand {
    #[command(about = "Rank composite link suggestions")]
    Links {
        #[arg(long, help = "Optional note path, filename, or alias to inspect")]
        note: Option<String>,
        #[arg(long, help = "Minimum score to include", default_value = "0.0")]
        min_score: String,
        #[arg(long, help = "Accept one suggestion by id")]
        accept: Option<String>,
        #[arg(long, help = "Reject one suggestion by id")]
        reject: Option<String>,
        #[arg(long, value_enum, help = "Filter by feedback status")]
        status: Option<SuggestLinkStatusArg>,
        #[arg(long, help = "Alias for --status accepted")]
        accepted: bool,
        #[arg(
            long,
            help = "Accept all pending suggestions above --min-score after previewing the queue"
        )]
        apply: bool,
        #[arg(
            long,
            requires = "apply",
            help = "Preview --apply without accepting suggestions"
        )]
        dry_run: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Report plain-text note mentions that could become links")]
    Mentions {
        #[arg(help = "Optional note path, filename, or alias to inspect")]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Report duplicate titles, alias collisions, and merge candidates")]
    Duplicates {
        #[command(flatten)]
        export: ExportArgs,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SuggestLinkStatusArg {
    Pending,
    Accepted,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SavedCommand {
    #[command(about = "List saved query and report definitions")]
    List,
    #[command(about = "Show one saved query or report definition")]
    Show {
        #[arg(help = "Saved report name")]
        name: String,
    },
    #[command(about = "Create a saved search, notes query, or Bases report")]
    Create {
        #[command(subcommand)]
        command: SavedCreateCommand,
    },
    #[command(about = "Delete one saved report definition")]
    Delete {
        #[arg(help = "Saved report name")]
        name: String,
    },
    #[command(about = "Run one saved query or report definition")]
    Run {
        #[arg(help = "Saved report name")]
        name: String,
        #[command(flatten)]
        export: ExportArgs,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CheckpointCommand {
    #[command(
        about = "Create or replace a named checkpoint from the current cache state",
        long_about = "Create or replace a named checkpoint from the current cache state. With --git, also tag the current commit as `checkpoint/<name>` (as `vulcan git snapshot` does, moving an older tag of that name), so one command records both the cache-level and the Git-level state. The tag is taken first, and nothing is recorded when it fails; it stays in this repository."
    )]
    Create {
        #[arg(help = "Checkpoint name")]
        name: String,
        #[arg(
            long,
            help = "Also tag the current commit as `checkpoint/<name>` (needs the Git permission)"
        )]
        git: bool,
    },
    #[command(about = "List saved scan and manual checkpoints")]
    List {
        #[command(flatten)]
        export: ExportArgs,
    },
}

/// Evaluation for exports that write note content.
#[derive(Debug, Clone, PartialEq, Eq, Args, Default)]
pub struct ExportEvaluateArgs {
    #[arg(
        long,
        help = "Replace Dataview, Tasks, Bases, and note embeds with their evaluated results, after content transforms"
    )]
    pub evaluate: bool,
    #[arg(
        long = "dataviewjs",
        value_enum,
        requires = "evaluate",
        help = "How evaluation treats dataviewjs blocks [default: on if the vault is trusted, else static]"
    )]
    pub dataview_js: Option<DataviewJsArg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ExportCommand {
    #[command(about = "Run or manage named export profiles from config")]
    Profile {
        #[command(subcommand)]
        command: ExportProfileCommand,
    },
    #[command(about = "Export matched notes as one combined Markdown document")]
    Markdown {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        transforms: ExportTransformArgs,
        #[command(flatten)]
        evaluate: ExportEvaluateArgs,
        #[arg(
            short = 'o',
            long = "path",
            help = "Destination Markdown file; omit to print the combined document to stdout"
        )]
        path: Option<PathBuf>,
        #[arg(long, help = "Optional top-level heading for the combined document")]
        title: Option<String>,
    },
    #[command(about = "Export matched notes with metadata and raw content as JSON")]
    Json {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        transforms: ExportTransformArgs,
        #[command(flatten)]
        evaluate: ExportEvaluateArgs,
        #[arg(
            short = 'o',
            long = "path",
            help = "Destination JSON file; omit to print the payload to stdout"
        )]
        path: Option<PathBuf>,
        #[arg(long, help = "Pretty-print the JSON payload")]
        pretty: bool,
    },
    #[command(about = "Export note query results as CSV")]
    Csv {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[arg(
            short = 'o',
            long = "path",
            help = "Destination CSV file; omit to print the rows to stdout"
        )]
        path: Option<PathBuf>,
    },
    #[command(about = "Export the resolved link graph for external tools")]
    Graph {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[arg(
            long,
            value_enum,
            default_value_t = GraphExportFormat::Json,
            help = "Output format: json ({nodes,edges}), dot (Graphviz), or graphml (XML)"
        )]
        format: GraphExportFormat,
        #[arg(
            short = 'o',
            long = "path",
            help = "Destination export file; omit to print the graph to stdout"
        )]
        path: Option<PathBuf>,
    },
    #[command(about = "Render matched notes as an EPUB book")]
    Epub {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        transforms: ExportTransformArgs,
        #[arg(
            short = 'o',
            long = "path",
            required = true,
            help = "Destination EPUB file"
        )]
        path: PathBuf,
        #[arg(long, help = "Optional book title; defaults to the vault folder name")]
        title: Option<String>,
        #[arg(long, help = "Optional EPUB author/creator metadata")]
        author: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t = EpubTocStyle::Tree,
            help = "Table of contents style: tree preserves directory hierarchy, flat lists notes in query order"
        )]
        toc: EpubTocStyle,
        #[arg(
            long,
            help = "Append indexed backlinks after each exported note chapter"
        )]
        backlinks: bool,
        #[arg(
            long,
            help = "Include each note's YAML frontmatter in a styled collapsible panel"
        )]
        frontmatter: bool,
    },
    #[command(
        about = "Export matched notes with their linked attachments, canvases, and drawings as a ZIP archive"
    )]
    Zip {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        transforms: ExportTransformArgs,
        #[command(flatten)]
        evaluate: ExportEvaluateArgs,
        #[arg(
            short = 'o',
            long = "path",
            required = true,
            help = "Destination ZIP archive"
        )]
        path: PathBuf,
    },
    #[command(about = "Export matched notes as an Outline-compatible hierarchy ZIP")]
    OutlineZip {
        #[arg(
            long,
            value_name = "NAME",
            conflicts_with_all = [
                "query",
                "query_json",
                "selection_json",
                "exclude_callouts",
                "exclude_headings",
                "exclude_frontmatter_keys",
                "exclude_inline_fields",
                "replace_rules",
                "collection_title",
                "remove_toc",
                "block_reference_policy",
                "excluded_target_policy",
                "link_transform"
            ],
            help = "Reuse [publish.outline.profiles.<name>] selection and rendering settings"
        )]
        profile: Option<String>,
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        transforms: ExportTransformArgs,
        #[arg(long, help = "Top-level Outline collection directory and import title")]
        collection_title: Option<String>,
        #[arg(long, help = "Strip Obsidian heading-link table-of-contents lists")]
        remove_toc: bool,
        #[arg(
            long,
            value_enum,
            help = "How to publish Obsidian block-reference links: error, plain-text, annotated-text, or custom"
        )]
        block_reference_policy: Option<OutlineBlockReferencePolicyArg>,
        #[arg(
            long,
            value_enum,
            help = "How to publish links to notes outside the query: error, plain-text, annotated-text, or custom"
        )]
        excluded_target_policy: Option<OutlineExcludedTargetPolicyArg>,
        #[arg(
            long,
            value_name = "VAULT_RELATIVE_JS_PATH",
            help = "Trusted pure-JavaScript transform used by custom link policies"
        )]
        link_transform: Option<PathBuf>,
        #[arg(
            short = 'o',
            long = "path",
            required = true,
            help = "Destination Outline ZIP archive"
        )]
        path: PathBuf,
        #[arg(
            long,
            help = "Validate and print the deterministic archive plan without writing"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Export matched notes as a SilverBullet space: a folder (for `silverbullet publish`) or a ZIP archive"
    )]
    SilverbulletSpace {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        transforms: ExportTransformArgs,
        #[arg(
            long,
            value_enum,
            default_value_t = GeneratedContentPolicyArg::Preserve,
            help = "Dataview queries (blocks and inline), Tasks blocks, and Bases embeds"
        )]
        queries: GeneratedContentPolicyArg,
        #[arg(
            long,
            value_enum,
            default_value_t = GeneratedContentPolicyArg::Preserve,
            help = "dataviewjs blocks and inline `$=` expressions"
        )]
        scripts: GeneratedContentPolicyArg,
        #[arg(
            long,
            value_enum,
            default_value_t = SpaceRuntimePolicyArg::Preserve,
            help = "Space Lua and Space Style blocks, `${…}` directives, and baked sections already in notes"
        )]
        space_runtime: SpaceRuntimePolicyArg,
        #[arg(
            long,
            value_enum,
            default_value_t = SpaceExcludedTargetPolicyArg::Error,
            help = "Links to notes the export leaves out"
        )]
        excluded_targets: SpaceExcludedTargetPolicyArg,
        #[arg(
            long = "dataviewjs",
            value_enum,
            help = "How evaluated scripts run [default: on if the vault is trusted, else static]"
        )]
        dataview_js: Option<DataviewJsArg>,
        #[arg(
            short = 'o',
            long = "path",
            required = true,
            help = "Destination directory, or a `.zip` archive"
        )]
        path: PathBuf,
        #[arg(
            long,
            help = "Plan and report the space, with output hashes, without writing"
        )]
        dry_run: bool,
    },
    #[command(about = "Export matched notes into a standalone SQLite database")]
    Sqlite {
        #[command(flatten)]
        query: ExportQueryArgs,
        #[command(flatten)]
        evaluate: ExportEvaluateArgs,
        #[arg(
            short = 'o',
            long = "path",
            required = true,
            help = "Destination SQLite database file"
        )]
        path: PathBuf,
    },
    #[command(about = "Write the cached search corpus as a static JSON index")]
    SearchIndex {
        #[arg(
            long,
            help = "Destination JSON file; omit to print the payload to stdout"
        )]
        path: Option<PathBuf>,
        #[arg(long, help = "Pretty-print the generated JSON payload")]
        pretty: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PublishCommand {
    #[command(about = "Publish and reconcile a configured Outline collection")]
    Outline {
        #[arg(help = "Profile name under [publish.outline.profiles.<name>]")]
        profile: String,
        #[arg(
            long,
            help = "Plan remote changes without mutating Outline or mapping state"
        )]
        dry_run: bool,
        #[arg(
            long,
            help = "Replace conflicting managed remote content with the canonical local result, and create documents even where an unmanaged document with the same title and parent exists"
        )]
        overwrite_conflicts: bool,
        #[arg(
            long = "overwrite-conflict",
            value_name = "SOURCE_PATH",
            action = ArgAction::Append,
            conflicts_with = "overwrite_conflicts",
            help = "Replace one conflicting managed document, or create it despite an unmanaged duplicate; repeat for additional source paths"
        )]
        overwrite_conflict: Vec<String>,
        #[arg(
            long,
            help = "Explicitly adopt matching durable pull bindings before publication"
        )]
        adopt_pulled: bool,
        #[arg(
            long,
            value_name = "PULL_PROFILE",
            requires = "adopt_pulled",
            help = "Adopt the bindings another Outline profile pulled into the vault (for the same collection) instead of this profile's"
        )]
        adopt_pulled_from: Option<String>,
        #[arg(
            long,
            value_name = "FILE",
            requires = "adopt_pulled",
            help = "Rebind pulled documents to the notes' current paths after moves: a JSON object or lines of `<remote-document-id> <path>`"
        )]
        adopt_map: Option<PathBuf>,
        #[arg(
            long,
            help = "Take over unmanaged Outline documents that match unmapped notes by title and parent (one candidate each) instead of reporting duplicate conflicts, reusing their attachments whose content matches; for a device or clone without this profile's mapping state"
        )]
        adopt_unmanaged: bool,
        #[arg(
            long,
            conflicts_with_all = ["dry_run", "overwrite_conflicts", "overwrite_conflict"],
            help = "Review remote conflicts in the terminal before applying approved overwrites"
        )]
        interactive: bool,
        #[arg(
            long,
            help = "Create and persist the configured collection title when collection_id is missing"
        )]
        create_collection: bool,
        #[arg(
            long,
            help = "Leave notes that fail the publication gate out of this run and report them, instead of refusing it; their existing remote documents are kept"
        )]
        skip_violations: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum OutlineCommand {
    #[command(about = "List, inspect, create, and modify Outline collections")]
    Collections {
        #[command(subcommand)]
        command: OutlineCollectionsCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum OutlineCollectionsCommand {
    #[command(about = "List accessible Outline collections and UUIDs")]
    List {
        #[arg(help = "Outline profile supplying base_url and token_env")]
        profile: String,
        #[arg(long, help = "Filter collection names")]
        query: Option<String>,
        #[arg(long, help = "List archived collections instead of active collections")]
        archived: bool,
    },
    #[command(about = "Show one Outline collection by UUID")]
    Show {
        #[arg(help = "Outline profile supplying base_url and token_env")]
        profile: String,
        #[arg(help = "Immutable Outline collection UUID")]
        collection_id: String,
    },
    #[command(about = "Create an Outline collection and bind its UUID to the profile")]
    Create {
        #[arg(help = "Outline profile supplying base_url and token_env")]
        profile: String,
        #[arg(help = "Name for the new Outline collection")]
        name: String,
        #[arg(long, help = "Collection landing-page description in Markdown")]
        description: Option<String>,
        #[arg(long, help = "Outline icon name or emoji")]
        icon: Option<String>,
        #[arg(
            long = "collection-color",
            id = "collection_color",
            value_name = "HEX",
            help = "Collection color accepted by Outline"
        )]
        color: Option<String>,
        #[arg(long, value_enum, help = "Default collection access permission")]
        permission: Option<OutlineCollectionPermissionArg>,
        #[arg(long, action = ArgAction::Set, help = "Allow public sharing links")]
        sharing: Option<bool>,
        #[arg(
            long,
            help = "Create remotely without writing collection_id into the profile"
        )]
        no_bind_profile: bool,
        #[arg(
            long,
            conflicts_with = "no_bind_profile",
            help = "Replace an existing profile collection_id when no publication state exists"
        )]
        replace_profile_collection: bool,
        #[arg(
            long,
            help = "Validate the creation and profile update without mutation"
        )]
        dry_run: bool,
    },
    #[command(about = "Update an Outline collection")]
    Update {
        #[arg(help = "Outline profile supplying base_url and token_env")]
        profile: String,
        #[arg(help = "Immutable Outline collection UUID")]
        collection_id: String,
        #[arg(long, help = "Replace the collection name")]
        name: Option<String>,
        #[arg(
            long,
            conflicts_with = "clear_description",
            help = "Replace the collection landing-page description"
        )]
        description: Option<String>,
        #[arg(long, help = "Remove the collection description")]
        clear_description: bool,
        #[arg(
            long,
            conflicts_with = "clear_icon",
            help = "Replace the collection icon"
        )]
        icon: Option<String>,
        #[arg(long, help = "Remove the collection icon")]
        clear_icon: bool,
        #[arg(
            long = "collection-color",
            id = "collection_color",
            value_name = "HEX",
            help = "Replace the collection color",
            conflicts_with = "clear_color"
        )]
        color: Option<String>,
        #[arg(
            long,
            conflicts_with = "collection_color",
            help = "Remove the collection color"
        )]
        clear_color: bool,
        #[arg(
            long,
            value_enum,
            conflicts_with = "clear_permission",
            help = "Replace the default collection access permission"
        )]
        permission: Option<OutlineCollectionPermissionArg>,
        #[arg(long, help = "Remove the default collection access permission")]
        clear_permission: bool,
        #[arg(long, action = ArgAction::Set, help = "Allow public sharing links")]
        sharing: Option<bool>,
        #[arg(long, help = "Show the requested changes without calling Outline")]
        dry_run: bool,
    },
    #[command(about = "Recoverably archive an Outline collection")]
    Archive {
        #[arg(help = "Outline profile supplying base_url and token_env")]
        profile: String,
        #[arg(help = "Immutable Outline collection UUID")]
        collection_id: String,
        #[arg(
            long,
            help = "Allow archiving a collection still referenced by a profile"
        )]
        allow_bound: bool,
        #[arg(long, help = "Show the archive action without calling Outline")]
        dry_run: bool,
    },
    #[command(about = "Restore an archived Outline collection")]
    Restore {
        #[arg(help = "Outline profile supplying base_url and token_env")]
        profile: String,
        #[arg(help = "Immutable Outline collection UUID")]
        collection_id: String,
        #[arg(long, help = "Show the restore action without calling Outline")]
        dry_run: bool,
    },
    #[command(about = "Bind an existing collection UUID to an Outline profile")]
    Bind {
        #[arg(help = "Outline profile to update")]
        profile: String,
        #[arg(help = "Existing immutable Outline collection UUID")]
        collection_id: String,
        #[arg(
            long,
            help = "Replace a different configured UUID when no publication state conflicts"
        )]
        replace_profile_collection: bool,
        #[arg(long, help = "Validate the binding without changing config")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutlineCollectionPermissionArg {
    Read,
    ReadWrite,
    Admin,
}

impl OutlineCollectionPermissionArg {
    #[must_use]
    pub fn as_outline_value(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "read_write",
            Self::Admin => "admin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PullCommand {
    #[command(about = "Pull and reconcile one configured Outline collection into the vault")]
    Outline {
        #[arg(help = "Profile name under [publish.outline.profiles.<name>]")]
        profile: String,
        #[arg(
            long,
            value_name = "VAULT_DIRECTORY",
            required = true,
            help = "Explicit relative vault directory for the imported Outline hierarchy"
        )]
        into: String,
        #[arg(long, help = "Plan local changes without writing notes or pull state")]
        dry_run: bool,
        #[arg(
            long,
            value_enum,
            value_name = "ACTION",
            conflicts_with_all = ["overwrite_conflicts", "conflict_markers", "interactive"],
            help = "Manage durable conflict markers: status, continue, or abort"
        )]
        conflict_operation: Option<ConflictOperationArg>,
        #[arg(
            long,
            conflicts_with_all = ["conflict_markers", "interactive"],
            help = "Replace every conflicting local note with the remote Outline result"
        )]
        overwrite_conflicts: bool,
        #[arg(
            long,
            conflicts_with_all = ["overwrite_conflicts", "interactive"],
            help = "Write diff3-style LOCAL/BASE/OUTLINE markers for every content conflict"
        )]
        conflict_markers: bool,
        #[arg(
            long,
            conflicts_with_all = ["dry_run", "overwrite_conflicts", "conflict_markers"],
            help = "Choose overwrite or conflict markers for each local/remote conflict"
        )]
        interactive: bool,
        #[arg(
            long,
            help = "Apply remote title and hierarchy changes as link-aware local note moves"
        )]
        apply_remote_moves: bool,
        #[arg(
            long,
            value_name = "REMOTE_ID",
            help = "Pull only this remote document subtree; repeat for multiple roots"
        )]
        root_document: Vec<String>,
        #[arg(
            long,
            value_name = "DEPTH",
            requires = "root_document",
            help = "Limit selected descendants below each remote root (root depth is zero)"
        )]
        max_depth: Option<usize>,
        #[arg(
            long,
            value_name = "REMOTE_ID",
            help = "Exclude this remote document and its descendants; repeat as needed"
        )]
        exclude_document: Vec<String>,
        #[arg(
            long,
            value_name = "COUNT",
            default_value_t = 10_000,
            help = "Abort before planning if the remote collection exceeds this document count"
        )]
        max_documents: usize,
        #[arg(
            long,
            value_name = "BYTES",
            default_value_t = 268_435_456,
            help = "Abort if listed remote Markdown exceeds this cumulative byte count"
        )]
        max_content_bytes: usize,
        #[arg(
            long,
            value_name = "COUNT",
            default_value_t = 10_000,
            help = "Abort if selected documents reference more attachments than this"
        )]
        max_attachments: usize,
        #[arg(
            long,
            value_name = "BYTES",
            default_value_t = 26_214_400,
            help = "Maximum bytes accepted for one downloaded attachment"
        )]
        max_attachment_bytes: usize,
        #[arg(
            long,
            value_name = "BYTES",
            default_value_t = 1_073_741_824,
            help = "Maximum cumulative attachment bytes downloaded by one pull invocation"
        )]
        max_total_attachment_bytes: usize,
        #[arg(
            long,
            value_name = "VAULT_DIRECTORY",
            conflicts_with_all = ["delete_missing", "interactive"],
            help = "Move documents missing from Outline into this recoverable vault directory"
        )]
        archive_missing: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["archive_missing", "interactive"],
            help = "Permanently delete managed local notes and attachments missing from Outline"
        )]
        delete_missing: bool,
        #[arg(
            long,
            value_name = "COUNT",
            requires = "delete_missing",
            help = "Confirm the exact live number of missing documents to delete"
        )]
        confirm_delete_count: Option<usize>,
        #[arg(
            long,
            value_name = "VAULT_DIRECTORY",
            conflicts_with = "delete_stale_attachments",
            help = "Move no-longer-referenced managed attachments into this recoverable directory"
        )]
        archive_stale_attachments: Option<String>,
        #[arg(
            long,
            conflicts_with = "archive_stale_attachments",
            help = "Permanently delete managed attachments no longer referenced by Outline"
        )]
        delete_stale_attachments: bool,
        #[arg(
            long,
            value_name = "COUNT",
            requires = "delete_stale_attachments",
            help = "Confirm the exact live number of stale managed attachments to delete"
        )]
        confirm_stale_attachment_delete_count: Option<usize>,
        #[arg(long, help = "Suppress auto-commit for pulled local note changes")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum IntegrationCommand {
    #[command(about = "List configured external-content routes")]
    List,
    #[command(
        about = "Show what each connector supports: route modes, route fields, and capabilities",
        after_help = "`--output markdown` prints the compatibility matrix kept in docs/reference/connectors.md; `--output json` prints the descriptors."
    )]
    Connectors,
    #[command(about = "Frontmatter bindings (`vulcan.bindings`) between notes and remote objects")]
    Binding {
        #[command(subcommand)]
        command: IntegrationBindingCommand,
    },
    #[command(about = "Show one configured route and its effective policy")]
    Show {
        #[arg(help = "Route name under [integrations.routes.<name>]")]
        name: String,
    },
    #[command(about = "Validate route profiles, topology, selectors, and ownership")]
    Validate {
        #[arg(help = "Optional route name; omit to validate every route together")]
        name: Option<String>,
    },
    #[command(about = "Plan one route without mutating the vault, Outline, or route state")]
    Plan {
        #[arg(help = "Configured route name")]
        name: String,
    },
    #[command(about = "Run one route using its configured direction and authority")]
    Run {
        #[arg(
            required_unless_present_any = ["all", "scheduled"],
            help = "Configured route name"
        )]
        name: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["name", "scheduled"],
            help = "Run every enabled route"
        )]
        all: bool,
        #[arg(
            long,
            conflicts_with_all = ["name", "all"],
            help = "Run enabled routes whose configured interval is due"
        )]
        scheduled: bool,
        #[arg(long, help = "Plan both sides without mutation")]
        dry_run: bool,
        #[arg(
            long,
            conflicts_with = "dry_run",
            help = "Review conflicts in the terminal when route authority is `review`"
        )]
        interactive: bool,
        #[arg(
            long,
            conflicts_with = "interactive",
            help = "Under `review` authority, write diff3 markers for overlapping edits instead of stopping; resolve them with `integration conflicts`"
        )]
        conflict_markers: bool,
        #[arg(long, help = "Suppress auto-commit for pulled local changes")]
        no_commit: bool,
    },
    #[command(about = "Show durable run, binding, and conflict status for one route")]
    Status {
        #[arg(help = "Configured route name")]
        name: String,
    },
    #[command(
        about = "Show, continue, or abort the conflicts a pull or mirror route marked for review",
        after_help = "A run with `--conflict-markers` writes diff3 markers for overlapping edits and the route refuses to run until they are reviewed. `continue` accepts the resolved files (it refuses while markers remain); `abort` restores the local side of the markers, so the next run meets the conflict again. Neither contacts the remote."
    )]
    Conflicts {
        #[arg(help = "Configured route name")]
        name: String,
        #[arg(
            value_enum,
            default_value = "status",
            help = "status, continue, or abort"
        )]
        operation: ConflictOperationArg,
        #[arg(
            long,
            help = "Report what would change without changing files or route state"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for files an abort restores")]
        no_commit: bool,
    },
    #[command(about = "List durable local-note to Outline-document identities for a route")]
    Bindings {
        #[arg(help = "Configured route name")]
        name: String,
    },
    #[command(
        about = "Continue from another Outline pull profile's bindings for notes under the route's local_root"
    )]
    AdoptPull {
        #[arg(help = "Configured route name")]
        name: String,
        #[arg(
            long,
            value_name = "PULL_PROFILE",
            help = "Outline profile whose pull state to adopt"
        )]
        from: String,
        #[arg(
            long,
            value_name = "FILE",
            help = "Current paths of notes moved since that pull: a JSON object or lines of `<remote-document-id> <path>`"
        )]
        adopt_map: Option<PathBuf>,
        #[arg(long, help = "Preview without recording identity state")]
        dry_run: bool,
    },
    #[command(about = "Adopt an existing local note as an existing Outline document")]
    Bind {
        #[arg(help = "Configured route name")]
        name: String,
        #[arg(help = "Immutable Outline document id")]
        remote_document_id: String,
        #[arg(help = "Existing Markdown path beneath the route local_root")]
        local_path: String,
        #[arg(long, help = "Validate and preview without recording identity state")]
        dry_run: bool,
    },
    #[command(about = "Remove identity state without deleting either document")]
    Unbind {
        #[arg(help = "Configured route name")]
        name: String,
        #[arg(help = "Immutable Outline document id")]
        remote_document_id: String,
        #[arg(long, help = "Preview without changing identity state")]
        dry_run: bool,
    },
    #[command(
        about = "Hand an rpg-engine page a pull route maps to a push route: the page becomes Vault leads"
    )]
    Adopt {
        #[arg(help = "Configured rpg-engine push route")]
        name: String,
        #[arg(help = "The note the push route pushes the page from, beneath its local_root")]
        local_path: String,
        #[arg(
            long,
            value_name = "PULL_ROUTE",
            help = "The rpg-engine pull route that maps the page"
        )]
        from: String,
        #[arg(
            long,
            value_name = "PAGE_ID",
            help = "The page's id, when the pulled note is not at LOCAL_PATH"
        )]
        page: Option<String>,
        #[arg(long, help = "Check without changing rpg-engine or route state")]
        dry_run: bool,
    },
    #[command(about = "Give the page an rpg-engine push route maps to a note to the app for good")]
    Detach {
        #[arg(help = "Configured rpg-engine push route")]
        name: String,
        #[arg(help = "The pushed note")]
        local_path: String,
        #[arg(long, help = "Check without changing rpg-engine or route state")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConflictOperationArg {
    Status,
    Continue,
    Abort,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ExportQueryArgs {
    #[arg(
        help = "Native note query DSL string; omit to export the full vault",
        conflicts_with_all = ["query_json", "selection_json"]
    )]
    pub query: Option<String>,
    #[arg(
        long = "query-json",
        help = "JSON note query payload; mutually exclusive with query/selection-json; omit all to export the full vault",
        conflicts_with_all = ["query", "selection_json"]
    )]
    pub query_json: Option<String>,
    #[arg(
        long = "selection-json",
        help = "Additive graph/query selection plan JSON; mutually exclusive with query/query-json",
        conflicts_with_all = ["query", "query_json"]
    )]
    pub selection_json: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct ExportTransformArgs {
    #[arg(
        long = "exclude-callout",
        help = "Drop callout blocks whose type/class matches this value; repeat to exclude multiple callouts"
    )]
    pub exclude_callouts: Vec<String>,
    #[arg(
        long = "exclude-heading",
        help = "Drop heading sections whose title matches this value; nested subsections are removed too"
    )]
    pub exclude_headings: Vec<String>,
    #[arg(
        long = "exclude-frontmatter-key",
        help = "Drop frontmatter keys whose normalized name matches this value; repeat to exclude multiple keys"
    )]
    pub exclude_frontmatter_keys: Vec<String>,
    #[arg(
        long = "exclude-inline-field",
        help = "Drop inline fields whose normalized name matches this value; repeat to exclude multiple keys"
    )]
    pub exclude_inline_fields: Vec<String>,
    #[arg(
        long = "replace-rule",
        num_args = 3,
        value_names = ["MODE", "PATTERN", "REPLACEMENT"],
        help = "Apply an ordered replacement rule to exported content; MODE must be `literal` or `regex`"
    )]
    pub replace_rules: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigImportCommand {
    #[command(about = "Import Obsidian core settings")]
    Core,
    #[command(about = "Import Obsidian CustomJS plugin settings")]
    Customjs,
    #[command(about = "Import Obsidian Dataview plugin settings")]
    Dataview,
    #[command(about = "Import Obsidian Folder Notes plugin settings")]
    FolderNotes,
    #[command(about = "Import Obsidian Templater plugin settings")]
    Templater,
    #[command(about = "Import Obsidian QuickAdd plugin settings")]
    Quickadd,
    #[command(about = "Import Obsidian Kanban plugin settings")]
    Kanban,
    #[command(about = "Import Obsidian Meta Bind plugin settings")]
    Metabind,
    #[command(about = "Import Obsidian Numerals plugin settings")]
    Numerals,
    #[command(about = "Import Obsidian Daily Notes and Periodic Notes settings")]
    PeriodicNotes,
    #[command(
        name = "tasknotes",
        about = "Import Obsidian TaskNotes plugin settings"
    )]
    TaskNotes,
    #[command(about = "Import Obsidian Tasks plugin settings")]
    Tasks,
    #[command(about = "Import Obsidian VCF Contacts plugin settings into contacts")]
    VcfContacts,
    #[command(about = "Import Obsidian Waypoint plugin settings into generated navigation")]
    Waypoint,
    #[command(
        name = "auto-link-title",
        about = "Import Obsidian Auto Link Title plugin settings into link-title enrichment"
    )]
    AutoLinkTitle,
    #[command(
        name = "local-images-plus",
        about = "Import Obsidian Local Images Plus plugin settings into asset localization"
    )]
    LocalImagesPlus,
    #[command(
        name = "languagetool",
        about = "Import Obsidian LanguageTool plugin settings into language diagnostics"
    )]
    Languagetool,
    #[command(
        about = "Import Obsidian Wikilink Types plugin settings into the relationship registry"
    )]
    WikilinkTypes,
    #[command(
        name = "wayback-archiver",
        about = "Import Obsidian Wayback Archiver plugin settings into web archive profiles"
    )]
    WaybackArchiver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PinTargetArg {
    Local,
    /// The device-wide [permissions] in daemon.toml.
    Device,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConfigTargetArg {
    Shared,
    Local,
    /// The device's daemon.toml: permission profiles go to its device-global
    /// [permissions], other settings to this vault's [[vault]] entry.
    Device,
    /// The device-wide defaults in daemon.toml, for every vault on the
    /// device; only [embedding] has one.
    DeviceWide,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ConfigImportArgs {
    #[arg(
        long = "preview",
        visible_alias = "dry-run",
        global = true,
        help = "Preview config changes without writing files"
    )]
    pub dry_run: bool,
    #[arg(
        long,
        global = true,
        conflicts_with = "dry_run",
        help = "Apply import changes explicitly"
    )]
    pub apply: bool,
    #[arg(
        long,
        global = true,
        value_enum,
        default_value_t = ConfigTargetArg::Shared,
        help = "Select the target Vulcan config file"
    )]
    pub target: ConfigTargetArg,
    #[arg(long, global = true, help = "Suppress auto-commit for this invocation")]
    pub no_commit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ConfigImportSelection {
    #[command(subcommand)]
    pub command: Option<ConfigImportCommand>,
    #[arg(
        long,
        conflicts_with = "list",
        help = "Import every detected Obsidian source in registry order"
    )]
    pub all: bool,
    #[arg(
        long,
        conflicts_with = "all",
        help = "List detectable import sources without writing files"
    )]
    pub list: bool,
    #[command(flatten)]
    pub args: ConfigImportArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigAliasCommand {
    #[command(about = "List effective command aliases")]
    List,
    #[command(about = "Create or update one command alias")]
    Set {
        #[arg(help = "Alias name under [aliases]")]
        name: String,
        #[arg(help = "Expansion inserted before clap parsing")]
        expansion: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Local,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Delete one command alias override")]
    Delete {
        #[arg(help = "Alias name under [aliases]")]
        name: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Local,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigPermissionsProfileCommand {
    #[command(about = "List effective permission profiles")]
    List,
    #[command(about = "Show one effective permission profile")]
    Show {
        #[arg(help = "Permission profile name")]
        name: String,
    },
    #[command(about = "Create one permission profile")]
    Create {
        #[arg(help = "Permission profile name")]
        name: String,
        #[arg(long, help = "Optional base profile to clone before writing overrides")]
        clone: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Set one permission profile field")]
    Set {
        #[arg(help = "Permission profile name")]
        name: String,
        #[arg(help = "Dimension such as read, write, network, config, or cpu_limit_ms")]
        dimension: String,
        #[arg(help = "TOML literal or bare string value to write")]
        value: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Accept the vault's synced definition of a permission profile for this device",
        long_about = "Copy the shared `.vulcan/config.toml` definition of a permission profile into this device's `.vulcan/config.local.toml`, or with `--target device` into the device-wide `[permissions]` of `daemon.toml`; neither is synced. A profile this device selects as a limit (`--permissions`, a registration's `--permissions-profile`, an MCP remote ceiling) must be a built-in or defined locally, so a push to the vault cannot widen it; pinning is the review step that accepts what the vault defines. Review the definition with `--dry-run` first. Later synced changes may narrow the pinned profile but not widen it."
    )]
    Pin {
        #[arg(help = "Permission profile name")]
        name: String,
        #[arg(
            long,
            value_enum,
            default_value_t = PinTargetArg::Local,
            help = "Where to copy it: this vault's config.local.toml, or the device-wide [permissions] in daemon.toml"
        )]
        target: PinTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
    },
    #[command(
        about = "Move a local permission profile into this device's daemon.toml",
        long_about = "Move a permission profile from the vault's `.vulcan/config.local.toml` to the device-global `[permissions]` table in `daemon.toml`. There it is valid as a device ceiling for every vault on this device, and it lives with the rest of the device's declarative configuration. An identical definition already in `daemon.toml` is fine; a different one is refused. Preview with `--dry-run`."
    )]
    Move {
        #[arg(help = "Permission profile name")]
        name: String,
        #[arg(long, help = "Preview the move without writing files")]
        dry_run: bool,
    },
    #[command(about = "Delete one permission profile override")]
    Delete {
        #[arg(help = "Permission profile name")]
        name: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigPermissionsCommand {
    #[command(about = "Run or manage named permission profiles")]
    Profile {
        #[command(subcommand)]
        command: ConfigPermissionsProfileCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigCommand {
    #[command(about = "Show the effective merged Vulcan config")]
    Show {
        #[arg(help = "Optional section path such as `periodic.daily` or `web.search`")]
        section: Option<String>,
    },
    #[command(about = "List supported config keys from the schema registry")]
    List {
        #[arg(help = "Optional section or category such as `web`, `periodic.daily`, or `plugins`")]
        section: Option<String>,
    },
    #[command(about = "Read a single effective config value")]
    Get {
        #[arg(help = "Dot-notation config key such as `periodic.daily.template`")]
        key: String,
    },
    #[command(about = "Open the interactive settings editor")]
    Edit {
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Write a single config value with schema validation")]
    Set {
        #[arg(help = "Dot-notation config key such as `periodic.daily.template`")]
        key: String,
        #[arg(help = "TOML literal or bare string value to write")]
        value: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Remove one config override and prune empty tables")]
    Unset {
        #[arg(help = "Dot-notation config key such as `periodic.daily.template`")]
        key: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Manage command aliases under [aliases]")]
    Alias {
        #[command(subcommand)]
        command: ConfigAliasCommand,
    },
    #[command(about = "Manage config-backed permission profiles")]
    Permissions {
        #[command(subcommand)]
        command: ConfigPermissionsCommand,
    },
    #[command(about = "Manage the vault's device-local config.local.toml")]
    Local {
        #[command(subcommand)]
        command: ConfigLocalCommand,
    },
    #[command(about = "Import compatible Obsidian plugin settings")]
    Import(ConfigImportSelection),
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigLocalCommand {
    #[command(
        about = "Move config.local.toml into this vault's entry in daemon.toml",
        long_about = "Move every setting in the vault's `.vulcan/config.local.toml` into the `config` table of this vault's `[[vault]]` entry in the device's `daemon.toml`, then delete the local file. The vault must be registered (`vulcan vault add`). Settings already present in `daemon.toml` with a different value are refused. Preview with `--dry-run`."
    )]
    Move {
        #[arg(long, help = "Preview the move without writing files")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PluginCommand {
    #[command(about = "List discovered and registered JS plugins")]
    List,
    #[command(about = "Enable one plugin in shared or local config")]
    Enable {
        #[arg(help = "Plugin name (defaults to .vulcan/plugins/<name>.js)")]
        name: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Disable one plugin in shared or local config")]
    Disable {
        #[arg(help = "Plugin name (defaults to .vulcan/plugins/<name>.js)")]
        name: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Create or update one plugin registration")]
    Set {
        #[arg(help = "Plugin name under [plugins.<name>]")]
        name: String,
        #[arg(long, help = "Optional plugin path override")]
        path: Option<String>,
        #[arg(long, help = "Remove any stored plugin path override")]
        clear_path: bool,
        #[arg(long, conflicts_with = "disable", help = "Mark the plugin enabled")]
        enable: bool,
        #[arg(long, conflicts_with = "enable", help = "Mark the plugin disabled")]
        disable: bool,
        #[arg(
            long = "add-event",
            value_enum,
            help = "Register a lifecycle event that should trigger this plugin"
        )]
        add_events: Vec<PluginEventArg>,
        #[arg(
            long = "remove-event",
            value_enum,
            help = "Remove a lifecycle event registration from this plugin"
        )]
        remove_events: Vec<PluginEventArg>,
        #[arg(
            long,
            value_enum,
            help = "Sandbox tier used when executing this plugin"
        )]
        sandbox: Option<PluginSandboxArg>,
        #[arg(long, help = "Remove any stored sandbox override")]
        clear_sandbox: bool,
        #[arg(
            long = "permission-profile",
            help = "Permission profile to apply when executing this plugin"
        )]
        permission_profile: Option<String>,
        #[arg(
            long = "clear-permission-profile",
            help = "Remove any stored permission-profile override"
        )]
        clear_permission_profile: bool,
        #[arg(long, help = "Human-readable plugin description")]
        description: Option<String>,
        #[arg(
            long = "clear-description",
            help = "Remove any stored plugin description"
        )]
        clear_description: bool,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Delete one plugin registration override")]
    Delete {
        #[arg(help = "Plugin name under [plugins.<name>]")]
        name: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ConfigTargetArg::Shared,
            help = "Config file to write: shared vault config, local override, or the device's daemon.toml"
        )]
        target: ConfigTargetArg,
        #[arg(long, help = "Preview the config change without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Execute one plugin's main(event, ctx) entrypoint")]
    Run {
        #[arg(help = "Plugin name to execute")]
        name: String,
    },
    #[command(
        about = "List CustomJS classes and run their invoke() scripts",
        long_about = "CustomJS-compatible vault classes ([customjs] in .vulcan/config.toml, importable with `vulcan config import customjs`). Each configured .js file holds one class; DataviewJS reaches an instance as customJS.<ClassName>. `invoke` and `startup` run invoke() methods like plugins do: they need a trusted vault and may write."
    )]
    Customjs {
        #[command(subcommand)]
        command: CustomJsCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum NumeralsCommand {
    #[command(about = "Show a note's evaluated Numerals blocks and inline calculations")]
    Eval {
        #[arg(help = "Note path, filename, or alias")]
        note: String,
    },
    #[command(about = "Write the results of a note's @[name::result] insertion lines")]
    Apply {
        #[arg(help = "Note path, filename, or alias")]
        note: String,
        #[arg(long, help = "Show the changes without writing them")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum MetabindCommand {
    #[command(about = "List a note's fields with their bound values and allowed values")]
    List {
        #[arg(help = "Note path, filename, or alias")]
        note: String,
    },
    #[command(about = "Write a value to a bind target, validated by the inputs bound to it")]
    Set {
        #[arg(help = "Note path, filename, or alias")]
        note: String,
        #[arg(help = "Bind target, as in the field (`level`, `stats.hp`, `Other Note#mood`)")]
        target: String,
        #[arg(
            help = "Value as the input takes it: `on`/`off` for toggles, a number, an option, or a comma-separated list",
            allow_hyphen_values = true
        )]
        value: String,
        #[arg(long, help = "Show the change without writing it")]
        dry_run: bool,
    },
    #[command(about = "Write the results of views with a write-back target")]
    Apply {
        #[arg(help = "Note path, filename, or alias")]
        note: String,
        #[arg(long, help = "Show the changes without writing them")]
        dry_run: bool,
    },
    #[command(
        about = "Press a button: run its actions in order",
        long_about = "Press a button: run its actions in order. Name the button by its `id` (a meta-bind-button block in the note, else a button template) or by a line of its block with --line. Text actions (updateMetadata, createNote, replaceInNote, insertIntoNote, regexpReplaceInNote, replaceSelf) edit notes; js and inlineJS actions and evaluated updates need `metabind.enable_js`, and JavaScript actions a trusted vault. Actions that need Obsidian's interface (command, open, input, Templater) are reported, not run."
    )]
    Press {
        #[arg(help = "Note path, filename, or alias")]
        note: String,
        #[arg(
            help = "Button id",
            required_unless_present = "line",
            conflicts_with = "line"
        )]
        button: Option<String>,
        #[arg(
            long,
            help = "A line of the meta-bind-button block, for buttons without an id"
        )]
        line: Option<usize>,
        #[arg(
            long,
            help = "Show the changes without writing them; JavaScript runs read-only"
        )]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CustomJsCommand {
    #[command(about = "List configured class files, loaded classes, and load errors")]
    List,
    #[command(about = "Run one class's invoke() method")]
    Invoke {
        #[arg(help = "Class name, as in customJS.<ClassName>")]
        class: String,
        #[arg(long, help = "Run with every vault write refused")]
        dry_run: bool,
    },
    #[command(about = "Run the invoke() method of each customjs.startup_scripts class, in order")]
    Startup {
        #[arg(long, help = "Run with every vault write refused")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SiteCommand {
    #[command(about = "Build a static website from the current vault profile")]
    Build {
        #[arg(long, help = "Named site profile to build")]
        profile: Option<String>,
        #[arg(long = "output-dir", help = "Override the profile output directory")]
        output_dir: Option<PathBuf>,
        #[arg(long, help = "Remove the output directory before writing fresh files")]
        clean: bool,
        #[arg(long, help = "Plan the build without writing files")]
        dry_run: bool,
        #[arg(long, help = "Keep watching the vault and rebuild after changes")]
        watch: bool,
        #[arg(long, help = "Fail when the site build reports publish diagnostics")]
        strict: bool,
        #[arg(long, help = "Alias for --strict for CI-style preview checks")]
        fail_on_warning: bool,
        #[arg(
            long,
            default_value_t = 100,
            help = "Watcher debounce window in milliseconds when site watch mode is enabled"
        )]
        debounce_ms: u64,
    },
    #[command(about = "Serve the generated static site from a lightweight local preview server")]
    Serve {
        #[arg(long, help = "Named site profile to serve")]
        profile: Option<String>,
        #[arg(long = "output-dir", help = "Override the profile output directory")]
        output_dir: Option<PathBuf>,
        #[arg(
            long,
            default_value_t = 4173,
            help = "Loopback port for the local preview server"
        )]
        port: u16,
        #[arg(long, help = "Keep watching the vault and rebuild after changes")]
        watch: bool,
        #[arg(long, help = "Fail when the served build reports publish diagnostics")]
        strict: bool,
        #[arg(long, help = "Alias for --strict for CI-style preview checks")]
        fail_on_warning: bool,
        #[arg(
            long,
            default_value_t = 100,
            help = "Watcher debounce window in milliseconds when site watch mode is enabled"
        )]
        debounce_ms: u64,
    },
    #[command(about = "List configured static-site profiles and their effective settings")]
    Profiles,
    #[command(about = "Run publish-focused diagnostics for a static-site profile")]
    Doctor {
        #[arg(long, help = "Named site profile to inspect")]
        profile: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ToolCommand {
    #[command(about = "List exposed skill command tools")]
    List,
    #[command(about = "Show one exposed skill command tool")]
    Show {
        #[arg(help = "Tool name, typically skill_<skill>_<command>")]
        name: String,
    },
    #[command(about = "Show shell usage for one exposed skill command tool")]
    Help {
        #[arg(help = "Tool name or CLI alias")]
        name: String,
    },
    #[command(about = "Scaffold a new skill-backed custom tool")]
    Init {
        #[arg(help = "Tool CLI alias and skill name to create")]
        name: String,
        #[arg(long, help = "Human-readable tool description")]
        description: Option<String>,
        #[arg(
            long = "command",
            default_value = "run",
            help = "Skill command id to generate"
        )]
        command: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ToolInitTemplateArg::Minimal,
            help = "Starter template to scaffold"
        )]
        template: ToolInitTemplateArg,
        #[arg(long, help = "Preview the scaffold without writing files")]
        dry_run: bool,
        #[arg(long, help = "Replace an existing scaffold")]
        overwrite: bool,
    },
    #[command(about = "Check exposed custom tools for authoring and packaging issues")]
    Lint {
        #[arg(help = "Optional tool name or CLI alias")]
        name: Option<String>,
        #[arg(long, help = "Treat warnings as failures")]
        strict: bool,
        #[arg(
            long,
            help = "Apply safe packaging fixes such as shebang and executable-bit repairs"
        )]
        fix: bool,
    },
    #[command(about = "Run declared examples for one exposed skill command tool")]
    Test {
        #[arg(help = "Tool name or CLI alias", required_unless_present = "all")]
        name: Option<String>,
        #[arg(
            long,
            conflicts_with = "name",
            help = "Run examples for every exposed tool"
        )]
        all: bool,
        #[arg(
            long = "example",
            requires = "name",
            help = "Run only the named example"
        )]
        example: Option<String>,
        #[arg(
            long = "update-expected",
            help = "Update file-backed expected outputs with the actual result"
        )]
        update_expected: bool,
        #[arg(long, help = "Run examples under a specific active permission profile")]
        profile: Option<String>,
    },
    #[command(about = "Report custom tool compatibility across execution surfaces")]
    Compat {
        #[arg(help = "Tool name or CLI alias")]
        name: String,
        #[arg(
            long,
            value_delimiter = ',',
            help = "Surfaces to check: cli,mcp,openai-tools,js"
        )]
        surface: Vec<String>,
    },
    #[command(about = "Emit TypeScript declarations for exposed skill command tools")]
    Types {
        #[arg(help = "Tool name or CLI alias", required_unless_present = "all")]
        name: Option<String>,
        #[arg(
            long,
            conflicts_with = "name",
            help = "Emit declarations for every exposed tool"
        )]
        all: bool,
    },
    #[command(about = "Run lint, examples, and compatibility checks for custom tools")]
    Ci {
        #[arg(long, help = "Run examples under a specific active permission profile")]
        profile: Option<String>,
        #[arg(
            long,
            value_delimiter = ',',
            help = "Compatibility surfaces to check: cli,mcp,openai-tools,js"
        )]
        surface: Vec<String>,
    },
    #[command(
        about = "Grant one tool, on this device, the exact host commands it declares",
        long_about = "Grant one tool, on this device, the exact host commands its `host_commands` metadata declares.\n\nThe grant records the vault, the tool, those argument vectors, and a digest of the tool's whole skill directory in Vulcan's user config, outside the vault. The tool may then pass exactly those argument vectors to host.exec() from its sandbox, even for callers without the execute permission, such as an MCP agent. Any change to the skill's files leaves the grant stale until it is granted again."
    )]
    Grant {
        #[arg(help = "Tool name or CLI alias")]
        name: String,
        #[arg(long, help = "Show the grant without saving it")]
        dry_run: bool,
    },
    #[command(about = "Remove one tool's host-command grant on this device")]
    Revoke {
        #[arg(help = "Tool name, typically skill_<skill>_<command>")]
        name: String,
        #[arg(long, help = "Report without removing the grant")]
        dry_run: bool,
    },
    #[command(
        about = "List this vault's host-command grants on this device and whether each applies"
    )]
    Grants,
    #[command(about = "Run one exposed skill command tool with validated JSON input")]
    Run {
        #[arg(help = "Tool name to execute")]
        name: String,
        #[arg(
            long = "input-json",
            conflicts_with = "input_file",
            help = "JSON object to pass as the tool input"
        )]
        input_json: Option<String>,
        #[arg(
            long = "input-file",
            conflicts_with = "input_json",
            help = "Read the tool input JSON object from this file, or '-' for stdin"
        )]
        input_file: Option<PathBuf>,
        #[arg(
            value_name = "ARGS",
            trailing_var_arg = true,
            allow_hyphen_values = true,
            help = "Custom CLI arguments declared by the tool"
        )]
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ToolInitTemplateArg {
    Minimal,
    Reader,
    Mutation,
    Exporter,
    Wrapper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PluginEventArg {
    #[value(name = "on_note_write")]
    OnNoteWrite,
    #[value(name = "on_note_create")]
    OnNoteCreate,
    #[value(name = "on_note_delete")]
    OnNoteDelete,
    #[value(name = "on_pre_commit")]
    OnPreCommit,
    #[value(name = "on_post_commit")]
    OnPostCommit,
    #[value(name = "on_scan_complete")]
    OnScanComplete,
    #[value(name = "on_refactor")]
    OnRefactor,
    #[value(name = "on_pre_publish")]
    OnPrePublish,
    #[value(name = "on_source_change")]
    OnSourceChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PluginSandboxArg {
    #[value(name = "strict")]
    Strict,
    #[value(name = "fs")]
    Fs,
    #[value(name = "net")]
    Net,
    #[value(name = "none")]
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct AgentInstallArgs {
    #[arg(
        long,
        help = "Force-refresh every bundled skill, including unmarked same-name skills"
    )]
    pub overwrite: bool,
    #[arg(
        long,
        value_name = "SKILL",
        action = clap::ArgAction::Append,
        help = "Replace and mark one same-name skill as Vulcan-managed; repeatable"
    )]
    pub reset: Vec<String>,
    #[arg(long, help = "Report what would be created or updated without writing")]
    pub dry_run: bool,
    #[arg(
        long,
        value_name = "DIR",
        help = "Install into DIR instead of the vault root, such as the repository root agents start in when the vault is a subdirectory"
    )]
    pub target: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AgentRuntimeArg {
    #[value(name = "generic")]
    Generic,
    #[value(name = "pi")]
    Pi,
    #[value(name = "codex")]
    Codex,
    #[value(name = "claude-code")]
    ClaudeCode,
    #[value(name = "gemini-cli")]
    GeminiCli,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct AgentPrintConfigArgs {
    #[arg(
        long,
        value_enum,
        default_value_t = AgentRuntimeArg::Generic,
        help = "Agent runtime to generate configuration guidance for"
    )]
    pub runtime: AgentRuntimeArg,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct AgentImportArgs {
    #[arg(
        long,
        help = "Write detected files into Vulcan's AGENTS/prompts/skills layout"
    )]
    pub apply: bool,
    #[arg(
        long,
        requires = "apply",
        help = "Create symlinks instead of copying file contents"
    )]
    pub symlink: bool,
    #[arg(long, help = "Replace existing destination files when contents differ")]
    pub overwrite: bool,
    #[arg(
        long,
        requires = "apply",
        help = "Suppress auto-commit for this invocation"
    )]
    pub no_commit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum AgentCommand {
    #[command(about = "Install or refresh bundled agent support files safely")]
    Install(AgentInstallArgs),
    #[command(about = "Print runtime-integration snippets and command contracts for this vault")]
    PrintConfig(AgentPrintConfigArgs),
    #[command(about = "Preview or import common external harness files into Vulcan's layout")]
    Import(AgentImportArgs),
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SkillCommand {
    #[command(about = "List visible bundled and user-defined skills")]
    List,
    #[command(about = "Read one skill's metadata and Markdown body")]
    Get {
        #[arg(help = "Skill name or relative path")]
        name: String,
    },
    #[command(about = "Read one skill's metadata and Markdown body")]
    Show {
        #[arg(help = "Skill name or relative path")]
        name: String,
    },
    #[command(about = "List Vulcan command declarations from skills")]
    Commands {
        #[arg(help = "Optional skill name or relative path")]
        name: Option<String>,
    },
    #[command(about = "Validate visible skill files and command metadata")]
    Validate,
    #[command(about = "Run one Vulcan-declared skill command")]
    Run {
        #[arg(help = "Skill name or relative path")]
        skill: String,
        #[arg(help = "Command id declared under metadata.vulcan.commands")]
        command: String,
        #[arg(long, conflicts_with = "input_file", help = "JSON input object")]
        input_json: Option<String>,
        #[arg(long, value_name = "PATH", help = "Read JSON input from a file")]
        input_file: Option<std::path::PathBuf>,
        #[arg(
            long = "arg",
            value_name = "KEY=VALUE",
            help = "Add a string field to the input object"
        )]
        input_args: Vec<String>,
        #[arg(
            long = "arg-json",
            value_name = "KEY=JSON",
            help = "Add a JSON-valued field to the input object"
        )]
        input_json_args: Vec<String>,
        #[arg(
            long = "arg-file",
            value_name = "KEY=PATH",
            help = "Read a string field for the input object from a file, or '-' for stdin"
        )]
        input_file_args: Vec<String>,
        #[arg(
            long = "arg-json-file",
            value_name = "KEY=PATH",
            help = "Read a JSON-valued field for the input object from a file, or '-' for stdin"
        )]
        input_json_file_args: Vec<String>,
    },
    #[command(
        about = "Run a skill command script by path",
        long_about = "Run a skill command script by path. This is the shebang target for scripts generated by `vulcan skill init --starter-command` and `vulcan agent install`."
    )]
    Exec {
        #[arg(help = "Path to a script declared by a nearby SKILL.md")]
        script: std::path::PathBuf,
        #[arg(long, conflicts_with = "input_file", help = "JSON input object")]
        input_json: Option<String>,
        #[arg(long, value_name = "PATH", help = "Read JSON input from a file")]
        input_file: Option<std::path::PathBuf>,
        #[arg(
            long = "arg",
            value_name = "KEY=VALUE",
            help = "Add a string field to the input object"
        )]
        input_args: Vec<String>,
        #[arg(
            long = "arg-json",
            value_name = "KEY=JSON",
            help = "Add a JSON-valued field to the input object"
        )]
        input_json_args: Vec<String>,
        #[arg(
            long = "arg-file",
            value_name = "KEY=PATH",
            help = "Read a string field for the input object from a file, or '-' for stdin"
        )]
        input_file_args: Vec<String>,
        #[arg(
            long = "arg-json-file",
            value_name = "KEY=PATH",
            help = "Read a JSON-valued field for the input object from a file, or '-' for stdin"
        )]
        input_json_file_args: Vec<String>,
    },
    #[command(about = "Scaffold a new Agent Skills-compatible skill")]
    Init {
        #[arg(help = "Skill directory name")]
        name: String,
        #[arg(long, help = "Skill description")]
        description: Option<String>,
        #[arg(long, help = "Also scaffold a command with this id")]
        starter_command: Option<String>,
        #[arg(long, help = "Preview without writing files")]
        dry_run: bool,
        #[arg(long, help = "Replace existing scaffold files")]
        overwrite: bool,
    },
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct InitArgs {
    #[arg(
        long,
        conflicts_with = "no_import",
        help = "Import all detected settings after initialization"
    )]
    pub import: bool,
    #[arg(
        long,
        conflicts_with = "import",
        help = "Suppress import detection suggestions after initialization"
    )]
    pub no_import: bool,
    #[arg(long, help = "Write AGENTS.md plus the bundled Vulcan skills")]
    pub agent_files: bool,
    #[arg(
        long,
        help = "Write .vulcan.toml at the enclosing Git repository root so commands run anywhere in the repository use this nested vault"
    )]
    pub repository_pointer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct PeriodicOpenArgs {
    #[arg(
        allow_hyphen_values = true,
        help = "Reference date for the period (defaults to today)"
    )]
    pub date: Option<String>,
    #[arg(long, help = "Create the note without opening it in the editor")]
    pub no_edit: bool,
    #[arg(long, help = "Suppress auto-commit for this invocation")]
    pub no_commit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DailyCommand {
    #[command(about = "Open or create the daily note for any date")]
    Open {
        #[arg(
            allow_hyphen_values = true,
            help = "Date to open: YYYY-MM-DD, today, yesterday, -1, +2w, last friday, ... (defaults to today)"
        )]
        date: Option<String>,
        #[arg(long, help = "Create the note without opening it in the editor")]
        no_edit: bool,
        #[arg(
            long,
            help = "Report the resolved date and path without creating or opening the note"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Open or create today's daily note (shorthand for `open today`)")]
    Today {
        #[arg(long, help = "Create the note without opening it in the editor")]
        no_edit: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Pick a day in an interactive calendar and edit its daily note")]
    Calendar {
        #[arg(
            allow_hyphen_values = true,
            help = "Initially selected date or month (YYYY-MM); defaults to today"
        )]
        date: Option<String>,
        #[arg(long, help = "Suppress auto-commit for notes created or edited here")]
        no_commit: bool,
    },
    #[command(about = "Display the newest existing daily note")]
    Latest,
    #[command(about = "Display one daily note's contents")]
    Show {
        #[arg(allow_hyphen_values = true, help = "Date to show (defaults to today)")]
        date: Option<String>,
    },
    #[command(about = "List daily notes and extracted schedule events")]
    List {
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "Start date for the listing window; without it the list starts at the oldest note"
        )]
        from: Option<String>,
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "End date for the listing window; without it the list runs to the newest note"
        )]
        to: Option<String>,
        #[arg(long, conflicts_with = "month", help = "Use the current week")]
        week: bool,
        #[arg(long, conflicts_with = "week", help = "Use the current month")]
        month: bool,
    },
    #[command(about = "Export daily-note events as an ICS calendar")]
    ExportIcs {
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "Start date for the export window"
        )]
        from: Option<String>,
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "End date for the export window"
        )]
        to: Option<String>,
        #[arg(long, conflicts_with = "month", help = "Use the current week")]
        week: bool,
        #[arg(long, conflicts_with = "week", help = "Use the current month")]
        month: bool,
        #[arg(long, help = "Write the generated calendar to this .ics file")]
        path: Option<PathBuf>,
        #[arg(long, help = "Calendar name to embed in the ICS export")]
        calendar_name: Option<String>,
    },
    #[command(about = "Append text to one daily note")]
    Append {
        #[arg(
            allow_hyphen_values = true,
            help = "Text to append; may start with `-`, as list items do"
        )]
        text: String,
        #[arg(long, help = "Optional heading to append under")]
        heading: Option<String>,
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "Date to append to, e.g. yesterday or 2026-04-03 (defaults to today)"
        )]
        date: Option<String>,
        #[arg(
            long,
            help = "Report the resulting note without writing it or creating a missing one"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum GitCommand {
    #[command(about = "Show staged, unstaged, and untracked files")]
    Status,
    #[command(about = "Show recent commit history")]
    Log {
        #[arg(
            long,
            default_value_t = 10,
            help = "Maximum number of commits to return"
        )]
        limit: usize,
    },
    #[command(about = "Show the current diff for one path or the whole vault")]
    Diff {
        #[arg(help = "Optional vault-relative path to diff")]
        path: Option<String>,
    },
    #[command(about = "Stage changed vault files and create a commit")]
    Commit {
        #[arg(short = 'm', long, help = "Commit message to use")]
        message: String,
    },
    #[command(
        about = "Tag or branch the current commit as a named snapshot",
        long_about = "Tag (or with --branch, branch) the current commit as a named, point-in-time snapshot: the `[git] branch` tip when one is configured, otherwise HEAD. Tags are annotated, so they record who took the snapshot and when. Uncommitted changes are not part of a snapshot; the report counts them. Snapshots stay in this repository: sync does not push them. A name that already names another commit is refused unless --replace moves it. `vulcan checkpoint create <name> --git` takes one together with a cache checkpoint."
    )]
    Snapshot {
        #[arg(help = "Tag or branch name, such as `before-refactor` or `snapshots/2026-12`")]
        name: String,
        #[arg(long, help = "Create a branch instead of an annotated tag")]
        branch: bool,
        #[arg(
            short = 'm',
            long,
            help = "Tag message (default: `Vulcan snapshot <name>`)"
        )]
        message: Option<String>,
        #[arg(
            long,
            help = "Move an existing snapshot of this name to the current commit"
        )]
        replace: bool,
        #[arg(long, help = "Report the snapshot without creating it")]
        dry_run: bool,
    },
    #[command(about = "Show per-line blame for one tracked file")]
    Blame {
        #[arg(help = "Vault-relative path to blame")]
        path: String,
    },
    #[command(
        about = "Commit the vault's accumulated changes as one configured batch",
        long_about = "Commit the vault's accumulated changes once, as `[git] strategy = \"batched\"` configures and as the daemon would. Use it from cron or a timer when no daemon runs. Paths you staged yourself are left alone, and nothing is committed during a merge, rebase, or detached HEAD. Agent messages need this device's `vulcan daemon config set-auto-commit-agent` consent; otherwise the batch falls back to deterministic groups."
    )]
    BatchCommit {
        #[arg(
            long,
            help = "Plan the commits, including any agent call, without committing"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Inspect, land, or abandon changesets (agents' staged work in separate worktrees)",
        long_about = "Inspect, land, or abandon changesets. An MCP agent's `changeset_begin` stages work on a `vulcan/changeset/<id>` branch checked out in a worktree under Vulcan's user state directory, outside the vault. Landing rebases the changeset onto the vault's branch if that moved, fast-forwards the branch under the vault write lock, re-indexes, and removes the changeset; a rebase conflict keeps it unchanged."
    )]
    Changeset {
        #[command(subcommand)]
        command: GitChangesetCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum GitChangesetCommand {
    #[command(about = "List changesets with their commits, uncommitted paths, and idle time")]
    List,
    #[command(about = "Show one changeset and what landing it would do")]
    Show {
        #[arg(help = "Changeset id")]
        id: String,
    },
    #[command(about = "Land a changeset on the vault's branch and remove it")]
    Land {
        #[arg(help = "Changeset id")]
        id: String,
        #[arg(
            long,
            short = 'm',
            help = "Commit uncommitted changeset changes with this message first"
        )]
        message: Option<String>,
        #[arg(long, help = "Report what landing would do without changing anything")]
        dry_run: bool,
    },
    #[command(about = "Delete a changeset, its branch, and its worktree without landing it")]
    Abandon {
        #[arg(help = "Changeset id")]
        id: String,
        #[arg(long, help = "Report the changeset without deleting it")]
        dry_run: bool,
    },
    #[command(
        about = "Remove idle changesets (by default empty ones idle for a day)",
        long_about = "Remove idle changesets. By default only empty changesets (nothing committed or changed) idle for at least a day go, as `changeset_begin` and `changeset_list` also do. `--include-work` also deletes changesets holding commits or uncommitted changes, which loses that work."
    )]
    Prune {
        #[arg(
            long,
            value_name = "DAYS",
            default_value_t = 1,
            help = "Minimum idle time in whole days (0 for any)"
        )]
        older_than: u64,
        #[arg(long, help = "Also remove changesets holding commits or changes")]
        include_work: bool,
        #[arg(long, help = "List what would be removed without removing it")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct SyncTargetArgs {
    #[arg(
        long,
        default_value = "origin",
        help = "Git remote to synchronize with"
    )]
    pub(crate) remote: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct SyncSelectionArgs {
    #[arg(
        help = "Optional registered wiki ID; omit to use the selected vault path",
        conflicts_with_all = ["all", "group"]
    )]
    pub(crate) wiki: Option<String>,
    #[arg(long, conflicts_with = "group", help = "Select every registered wiki")]
    pub(crate) all: bool,
    #[arg(long, conflicts_with = "all", help = "Select a registered wiki group")]
    pub(crate) group: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum TermuxNetworkArg {
    #[default]
    Any,
    Unmetered,
    Cellular,
    NotRoaming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NetworkNotificationModeArg {
    Immediate,
    Ignore,
    Count,
    Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ForgeKindArg {
    Forgejo,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncForgeCommand {
    #[command(
        about = "Save this device's forge settings for a vault (the token stays in an environment variable)",
        long_about = "Save the forge URL, repository, and the NAME of the environment variable that holds the API token. Settings are device-local and never read from vault files, because a synced value could redirect your token to another host. The token needs write access to the repository's deploy keys."
    )]
    Set {
        #[arg(long, value_enum, default_value = "forgejo", help = "Forge software")]
        kind: ForgeKindArg,
        #[arg(long, help = "Forge base URL, for example https://git.example.com")]
        url: String,
        #[arg(long, help = "Repository as `owner/name`")]
        repo: String,
        #[arg(
            long,
            value_name = "VAR",
            help = "Environment variable that holds an API token"
        )]
        token_env: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            help = "Public OAuth2 client ID for `sync forge login`"
        )]
        oauth_client_id: Option<String>,
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(long, help = "Validate without saving")]
        dry_run: bool,
    },
    #[command(
        about = "Set up forge settings from the Git remote, optionally sharing them with other administrators",
        long_about = "Derive the forge host and owner/name from the Git remote, so only the adapter kind and credential need stating. With --kind, settings come from the flags plus the remote. Without it, the remote's published settings are looked up and only saved locally with --adopt, because anyone who can push can change them. --publish shares the non-secret settings (kind, OAuth client ID, and an API URL only if it differs) so other machines can adopt them. The API URL must be on the Git remote's host unless --allow-other-host is given."
    )]
    Init {
        #[arg(
            long,
            value_enum,
            help = "Forge software; omit to look up shared settings"
        )]
        kind: Option<ForgeKindArg>,
        #[arg(long, help = "API base URL; defaults to https://<remote host>")]
        url: Option<String>,
        #[arg(
            long,
            help = "Repository as `owner/name`; defaults to the remote's path"
        )]
        repo: Option<String>,
        #[arg(
            long,
            value_name = "VAR",
            help = "Environment variable that holds an API token"
        )]
        token_env: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            help = "Public OAuth2 client ID for `sync forge login`"
        )]
        oauth_client_id: Option<String>,
        #[arg(long, help = "Save the remote's shared settings locally")]
        adopt: bool,
        #[arg(
            long,
            help = "Publish these settings to the remote for other administrators"
        )]
        publish: bool,
        #[arg(
            long,
            help = "Allow an API URL on a different host than the Git remote"
        )]
        allow_other_host: bool,
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(long, help = "Show what would happen without saving or publishing")]
        dry_run: bool,
    },
    #[command(
        about = "Log in to the forge with OAuth (opens your browser; no token to copy)",
        long_about = "Authorize Vulcan with the forge's OAuth app (authorization code with PKCE and a loopback redirect to 127.0.0.1). Needs an OAuth client ID from `sync forge init --oauth-client-id`. Prints the URL, tries to open a browser, and waits for the redirect. The login is stored device-locally with owner-only permissions and refreshes automatically; nothing is stored in the vault."
    )]
    Login {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(long, help = "Only print the URL; do not try to open a browser")]
        no_browser: bool,
        #[arg(long, default_value_t = 300, help = "Seconds to wait for the browser")]
        timeout_seconds: u64,
    },
    #[command(
        about = "Remove the local OAuth login (revoke the app in the forge to invalidate it)"
    )]
    Logout {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
    },
    #[command(
        name = "authorize-self",
        about = "Add this device's key as a deploy key on the forge, without needing a registration",
        long_about = "Install this installation's device key as a Vulcan-managed, write-capable deploy key through the forge API, using your OAuth login or API token. Idempotent: an existing key with the same public key is left alone. This is how you authorize your own device before it can reach the repository at all; `vulcan vault enroll` does it for you."
    )]
    AuthorizeSelf {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(long, help = "Optional display label for the deploy key's title")]
        label: Option<String>,
        #[arg(
            long,
            help = "Show what would change without calling the forge's write API"
        )]
        dry_run: bool,
    },
    #[command(about = "Show the saved forge settings (never the token)")]
    Show {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
    },
    #[command(about = "Remove the saved forge settings")]
    Clear {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(long, help = "Preview without removing")]
        dry_run: bool,
    },
    #[command(
        about = "Make the forge's deploy keys match the device registrations",
        long_about = "Add a write-capable deploy key for every placeholder or registered device, and remove the key only for an explicitly revoked device. Vulcan-managed keys without a registration are reported, never removed; keys without the Vulcan title marker are never touched. The registration list is trusted as written by anyone who can push, so review `vulcan sync devices list` and use --dry-run first."
    )]
    Sync {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(
            long,
            conflicts_with = "wiki",
            help = "Run for every registered Git vault that has forge settings, each with its own token, permissions, and result"
        )]
        all_wikis: bool,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(long, help = "Show the plan without changing the forge")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncTransportCommand {
    #[command(
        about = "Authenticate this vault's Git sync with the device key (SSH remotes only)",
        long_about = "Authenticate Vulcan's own Git operations, including the daemon's, with this installation's device key. The device key must already be authorized on the remote, for example as a deploy key. Nothing global changes. By default it also sets a Vulcan-owned, repository-local core.sshCommand so plain `git` in this repository uses the key too; the value falls back to ordinary ssh if the vulcan executable it names disappears, and another tool's existing core.sshCommand is left alone and reported. Use --no-git-config to opt out."
    )]
    Bind {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(
            long,
            conflicts_with = "wiki",
            help = "Bind every registered Git vault whose remote accepts the device key; each vault has its own result"
        )]
        all_wikis: bool,
        #[arg(long, default_value = "origin", help = "Git remote that sync uses")]
        remote: String,
        #[arg(
            long,
            conflicts_with = "no_git_config",
            help = "Require configuring plain git too (fail if another tool owns core.sshCommand)"
        )]
        git_config: bool,
        #[arg(
            long,
            help = "Do not configure plain git: leave core.sshCommand alone and remove a Vulcan-owned one"
        )]
        no_git_config: bool,
        #[arg(long, help = "Preview without writing anything")]
        dry_run: bool,
    },
    #[command(about = "Show whether the device-key transport binding is usable")]
    Status {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
    },
    #[command(
        about = "Reach the remote the way Vulcan does and the way plain git does, and compare",
        long_about = "Run one bounded `git ls-remote` against the remote with Vulcan's own transport (the device key when bound) and one with plain git as a person or agent would run it in the repository (its core.sshCommand, or ambient ssh). Differences point at an orphaned or foreign core.sshCommand, a moved vulcan executable, or a key the remote does not accept. Key paths are redacted."
    )]
    Test {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(long, default_value = "origin", help = "Git remote to reach")]
        remote: String,
        #[arg(long, help = "Also print the SSH command each path uses")]
        show_commands: bool,
    },
    #[command(about = "Remove the binding and any Vulcan-owned core.sshCommand")]
    Unbind {
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(long, help = "Preview without writing anything")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncScheduleCommand {
    #[command(about = "Show the saved settings of a managed Termux sync job")]
    Show {
        #[arg(help = "Registered wiki ID")]
        wiki: String,
    },
    #[command(about = "Update a managed Termux sync job, preserving unspecified settings")]
    Set {
        #[arg(help = "Registered wiki ID")]
        wiki: String,
        #[arg(long, help = "Approximate Android interval in minutes (minimum 15)")]
        period_minutes: Option<u32>,
        #[arg(long, value_enum, help = "Required network type")]
        network: Option<TermuxNetworkArg>,
        #[arg(long, help = "Require charging: true or false")]
        charging: Option<bool>,
        #[arg(long, help = "Require battery not low: true or false")]
        battery_not_low: Option<bool>,
        #[arg(long, help = "Retain the Android job across reboots: true or false")]
        persisted: Option<bool>,
        #[arg(
            long,
            value_enum,
            help = "Network failure notices: immediate, ignore, count, or duration"
        )]
        network_notification_mode: Option<NetworkNotificationModeArg>,
        #[arg(long, help = "Notify after this many consecutive network failures")]
        network_failure_count: Option<u32>,
        #[arg(
            long,
            help = "Notify after this many minutes of observed network failures"
        )]
        network_failure_minutes: Option<u32>,
        #[arg(long, help = "Preview the updated settings without rescheduling")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum EditorCommand {
    #[command(about = "Install, refresh, or inspect the bundled vulcan.nvim plugin for Neovim")]
    Nvim {
        #[command(subcommand)]
        command: EditorPluginCommand,
    },
    #[command(
        about = "Install, refresh, or inspect the bundled vulcan.vim plugin for Vim (with yegappan/lsp)"
    )]
    Vim {
        #[command(subcommand)]
        command: EditorPluginCommand,
    },
    #[command(
        about = "Install, refresh, or inspect the bundled vulcan.el package for Emacs (with Eglot)"
    )]
    Emacs {
        #[command(subcommand)]
        command: EditorPluginCommand,
    },
    #[command(
        about = "Merge, inspect, or print Helix configuration for vulcan lsp and its keybindings"
    )]
    Helix {
        #[command(subcommand)]
        command: HelixCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum HelixCommand {
    #[command(
        about = "Print languages.toml and config.toml entries to merge into Helix's configuration"
    )]
    PrintConfig {
        #[arg(
            long,
            value_enum,
            help = "Print only one file (both by default, each under a heading comment)"
        )]
        only: Option<HelixConfigFileArg>,
    },
    #[command(
        about = "Merge the entries into Helix's languages.toml and config.toml, keeping your own"
    )]
    Install {
        #[arg(
            long,
            value_name = "DIR",
            help = "Helix configuration directory (default: Helix's)"
        )]
        dir: Option<std::path::PathBuf>,
        #[arg(long, help = "Also replace entries you set, changed, or removed")]
        force: bool,
        #[arg(long, help = "Show the changes as a diff without writing")]
        dry_run: bool,
    },
    #[command(about = "Show which of Vulcan's entries Helix's configuration holds")]
    Status {
        #[arg(
            long,
            value_name = "DIR",
            help = "Helix configuration directory (default: Helix's)"
        )]
        dir: Option<std::path::PathBuf>,
    },
    #[command(about = "Remove the entries Vulcan merged in")]
    Uninstall {
        #[arg(
            long,
            value_name = "DIR",
            help = "Helix configuration directory (default: Helix's)"
        )]
        dir: Option<std::path::PathBuf>,
        #[arg(long, help = "Also remove Vulcan's entries you changed since")]
        force: bool,
        #[arg(long, help = "Show the changes as a diff without writing")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HelixConfigFileArg {
    #[value(name = "languages")]
    Languages,
    #[value(name = "keys")]
    Keys,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum EditorPluginCommand {
    #[command(about = "Install or refresh the plugin (the editor's package directory by default)")]
    Install {
        #[arg(long, value_name = "DIR", help = "Install into DIR instead")]
        dir: Option<std::path::PathBuf>,
        #[arg(
            long,
            help = "Replace a copy Vulcan did not install or one with local changes"
        )]
        force: bool,
        #[arg(long, help = "Show what would change without writing")]
        dry_run: bool,
    },
    #[command(about = "Show whether the installed copy matches this binary")]
    Status {
        #[arg(long, value_name = "DIR", help = "Inspect DIR instead")]
        dir: Option<std::path::PathBuf>,
    },
    #[command(about = "Print the default install directory")]
    Path,
    #[command(about = "Remove a copy Vulcan installed")]
    Uninstall {
        #[arg(long, value_name = "DIR", help = "Remove from DIR instead")]
        dir: Option<std::path::PathBuf>,
        #[arg(
            long,
            help = "Also remove a copy Vulcan did not install or one with local changes"
        )]
        force: bool,
        #[arg(long, help = "Show what would be removed without removing it")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DeviceCommand {
    #[command(about = "Inspect this installation's device identity without changing it")]
    Show,
    #[command(about = "Initialize this installation's Ed25519 device identity")]
    Init {
        #[arg(long, help = "Preview initialization without generating a key")]
        dry_run: bool,
    },
    #[command(about = "Export this installation's canonical public device key")]
    PublicKey,
    #[command(subcommand, about = "Inspect where this device's private key is kept")]
    Key(DeviceKeyCommand),
    #[command(about = "Show or edit this device's non-secret transport policy and known forges")]
    Config {
        #[command(subcommand)]
        command: DeviceConfigCommand,
    },
    #[command(
        about = "Replace this installation's device key without breaking any vault",
        long_about = "Stage a new key, authorize and prove it in every vault bound to the current key (through the forge when this machine holds the authority), and only then make it the active identity and rebind each vault. If any vault cannot be proven yet, nothing changes and the command lists the pending steps; re-run it afterwards, or pass --activate-anyway to switch now (those vaults fail closed until re-enrolled). The old identity is archived, never deleted, and the old device stays registered until you pass --revoke-old or run `vulcan devices revoke`. Its recovery backups are kept."
    )]
    Replace {
        #[arg(
            long,
            help = "Activate the new key even if some vaults could not be proven"
        )]
        activate_anyway: bool,
        #[arg(
            long,
            help = "Also revoke the old device's registrations and deploy keys, in each vault where the new key is proven"
        )]
        revoke_old: bool,
        #[arg(long, help = "Permit an interactive forge login")]
        login: bool,
        #[arg(
            long,
            default_value = "origin",
            help = "Git remote the vaults sync with"
        )]
        remote: String,
        #[arg(long, help = "Show what would happen without changing anything")]
        dry_run: bool,
    },
    #[command(
        hide = true,
        about = "Run ssh with the device key; used as core.sshCommand by `sync transport bind`"
    )]
    SshCommand {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    #[command(
        about = "Restrict existing device identity storage to the current user without touching key material"
    )]
    RepairPermissions {
        #[arg(long, help = "Preview which artifacts would be restricted")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DeviceKeyCommand {
    #[command(
        about = "Show the device key's custody provider, its state, and what it can do",
        after_help = "Notes:\n  Reads only: it never creates, unlocks, signs, or prompts. The provider is\n  file_v1 (an owner-only OpenSSH key file: unattended and exportable, not\n  encrypted or keychain-backed); system_secret_v1 and ssh_agent_v1 are reserved\n  and report `unsupported` in this build. States: available, missing,\n  unavailable, invalid, unsupported, or unknown. Each capability is supported,\n  unsupported, or unknown."
    )]
    Status,
    #[command(
        about = "Prove the custody provider holds this device's key by signing a fresh challenge",
        after_help = "Notes:\n  Signs a random challenge in a namespace used for nothing else and checks the\n  signature against the identity's public key. Nothing is written, and no vault\n  or remote is contacted. Exits non-zero when the provider cannot sign or holds\n  a different key."
    )]
    Verify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TransportPolicyArg {
    DeviceKey,
    Ambient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LoginModeArg {
    Auto,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DeviceConfigCommand {
    #[command(about = "Show the effective device configuration, defaults included")]
    Show,
    #[command(
        about = "Set the default transport: the device key (default) or ambient SSH credentials",
        long_about = "Set how this installation authenticates Git over SSH by default. `device-key` enrolls and binds the device key for SSH remotes; `ambient` leaves authentication to your own SSH setup. A per-host override from `set-forge --transport` wins."
    )]
    SetTransport {
        #[arg(value_enum, help = "device-key or ambient")]
        policy: TransportPolicyArg,
        #[arg(long, help = "Validate without saving")]
        dry_run: bool,
    },
    #[command(
        about = "Add or replace what this device knows about a forge host",
        long_about = "Record a forge host: the adapter kind, a public OAuth client ID, an API token variable (a name, never a token), a per-host transport override, and whether `vault enroll` may start an interactive login. Replaces any existing entry for the host. Stored in device.toml beside daemon.toml; never read from a vault or remote."
    )]
    SetForge {
        #[arg(help = "Hostname only, for example forge.example.com")]
        host: String,
        #[arg(long, value_enum, help = "Forge software; required with a credential")]
        kind: Option<ForgeKindArg>,
        #[arg(
            long,
            value_name = "ID",
            help = "Public OAuth2 client ID for `sync forge login`"
        )]
        oauth_client_id: Option<String>,
        #[arg(
            long,
            value_name = "VAR",
            help = "Environment variable holding an API token"
        )]
        token_env: Option<String>,
        #[arg(
            long,
            value_enum,
            help = "Override the default transport for this host"
        )]
        transport: Option<TransportPolicyArg>,
        #[arg(
            long,
            value_enum,
            default_value = "auto",
            help = "auto: log in interactively only when attached to a terminal"
        )]
        login: LoginModeArg,
        #[arg(long, help = "Validate without saving")]
        dry_run: bool,
    },
    #[command(
        about = "Set where routable reads run by default: direct, daemon, or auto",
        long_about = "Set this device's default for routable reads (`query`, keyword `search`, `ls`, `tasks query`, and `graph stats|hubs|path`). `direct` reads the vault's cache in the command's own process; `daemon` asks the running daemon and fails when it cannot answer; `auto` asks the daemon when it hosts the vault and runs directly otherwise. `--route` and `VULCAN_ROUTE` override it for one command or shell."
    )]
    SetRoute {
        #[arg(value_enum, help = "direct, daemon, or auto")]
        route: RouteMode,
        #[arg(long, help = "Validate without saving")]
        dry_run: bool,
    },
    #[command(about = "Clear the default route, so routable reads run directly")]
    ClearRoute {
        #[arg(long, help = "Validate without saving")]
        dry_run: bool,
    },
    #[command(about = "Remove a forge host entry")]
    RemoveForge {
        #[arg(help = "Hostname of the entry to remove")]
        host: String,
        #[arg(long, help = "Validate without saving")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DevicesCommand {
    #[command(about = "List this installation and registered vaults' device inventory")]
    List {
        #[arg(
            long,
            help = "Use local recovery refs and labels without observing remotes"
        )]
        offline: bool,
    },
    #[command(
        about = "Retire a device in every registered Git vault: revoke its registration and remove its deploy key",
        long_about = "For each registered Git vault, tombstone the device's registration and remove only the deploy keys Vulcan installed for it through that vault's forge. It never adds keys and never touches other devices or keys without the Vulcan marker. Each vault has its own result and one failing vault does not affect the others. This reaches only the vaults registered on this machine; a lost device may be enrolled elsewhere too. Use `vulcan sync devices revoke` for a single vault."
    )]
    Revoke {
        #[arg(help = "Full `vdev1_` device ID")]
        device_id: String,
        #[arg(
            long,
            default_value = "origin",
            help = "Git remote the vaults sync with"
        )]
        remote: String,
        #[arg(long, help = "Show what would change without changing anything")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncDeviceCommand {
    #[command(about = "List remote per-device safety backups")]
    List {
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(
            long,
            help = "List local recovery refs and labels without observing the remote"
        )]
        offline: bool,
    },
    #[command(
        about = "Create a registration placeholder for a device that has not synced yet",
        long_about = "Create a key-bearing placeholder registration in the Git remote. Take the public key from `vulcan device public-key` on the device and check the device ID against `vulcan device show` there. The device replaces the placeholder with its own registration on its first successful sync. The registration list is trusted as written by anyone who can push."
    )]
    Register {
        #[arg(
            long,
            value_name = "FILE",
            help = "Public key file (`-` reads stdin); the comment is dropped"
        )]
        public_key: PathBuf,
        #[arg(long, help = "Optional display label")]
        label: Option<String>,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(long, help = "Preview without writing to the remote")]
        dry_run: bool,
    },
    #[command(about = "Mark a device registration revoked, keeping the tombstone")]
    Revoke {
        #[arg(help = "Full `vdev1_` device ID")]
        device_id: String,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(long, help = "Preview without writing to the remote")]
        dry_run: bool,
    },
    #[command(about = "Delete a device registration entirely; removes no forge key")]
    Unregister {
        #[arg(help = "Full `vdev1_` device ID")]
        device_id: String,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(long, help = "Preview without deleting the remote ref")]
        dry_run: bool,
    },
    #[command(about = "Set a shared display name for a device ID")]
    SetName {
        #[arg(help = "Full device ID shown by `vulcan sync devices list`")]
        device_id: String,
        #[arg(help = "Friendly name to show in device lists")]
        name: String,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[arg(long, help = "Validate without writing the name")]
        dry_run: bool,
    },
    #[command(about = "Clear a shared device display name")]
    ClearName {
        #[arg(help = "Full device ID shown by `vulcan sync devices list`")]
        device_id: String,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[arg(long, help = "Validate without clearing the name")]
        dry_run: bool,
    },
    #[command(about = "Fetch one device backup into a durable local recovery ref")]
    Fetch {
        #[arg(help = "Device ID shown by `vulcan sync devices list`")]
        device_id: String,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(
            long,
            help = "Show the refs that would be fetched without changing them"
        )]
        dry_run: bool,
    },
    #[command(
        name = "prune-backup",
        alias = "remove",
        about = "Prune an integrated remote safety backup; device, Git, and vault access are unchanged"
    )]
    Remove {
        #[arg(help = "Device ID whose remote backup should be pruned")]
        device_id: String,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(long, help = "Verify eligibility without deleting the remote ref")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncCommand {
    #[command(about = "Install registered device keys as deploy keys on the vault's forge")]
    Forge {
        #[command(subcommand)]
        command: SyncForgeCommand,
    },
    #[command(about = "Bind Git sync to this installation's device key over SSH (optional)")]
    Transport {
        #[command(subcommand)]
        command: SyncTransportCommand,
    },
    #[command(about = "Inspect, recover, or retire remote per-device safety backups")]
    Devices {
        #[command(subcommand)]
        command: SyncDeviceCommand,
    },
    #[command(about = "Inspect or update a managed Android/Termux sync schedule")]
    Schedule {
        #[command(subcommand)]
        command: SyncScheduleCommand,
    },
    #[command(
        about = "Clone a Git remote with sync-ready platform defaults",
        after_help = VAULT_CLONE_AFTER_HELP
    )]
    Clone {
        #[arg(help = "Git remote URL or local repository path")]
        remote: String,
        #[arg(help = "New worktree directory to create")]
        path: PathBuf,
        #[arg(
            long,
            help = "Device-local wiki ID (lowercase, digits, `-`/`_`, max 64 chars); defaults to the destination name"
        )]
        id: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t,
            help = "Managed-directory capability profile"
        )]
        profile: ManagedDirectoryProfileArg,
        #[arg(long, action = ArgAction::Append, help = "Add the wiki to a local group")]
        group: Vec<String>,
        #[arg(
            long,
            help = "Create Git metadata in this directory; Android defaults below the private Vulcan data directory"
        )]
        git_dir: Option<PathBuf>,
        #[arg(
            long,
            value_enum,
            help = "Filesystem policy; defaults to android-shared in Termux and native elsewhere"
        )]
        platform: Option<ClonePlatformArg>,
        #[arg(long, help = "Permission profile used by future daemon requests")]
        permissions_profile: Option<String>,
        #[arg(
            long,
            help = "Skip device-key enrollment (treat the transport policy as ambient) for this run"
        )]
        no_device_key: bool,
        #[arg(
            long,
            help = "Keep syncing Obsidian's per-device workspace files instead of adding them to the vault's .gitignore"
        )]
        keep_device_files: bool,
        #[arg(
            long,
            help = "Permit an interactive forge login when enrolling (otherwise only on a terminal when the forge allows it)"
        )]
        login: bool,
        #[arg(long, help = "Validate and report without cloning or registering")]
        dry_run: bool,
    },
    #[command(about = "Run one finite Git synchronization cycle")]
    Run {
        #[command(flatten)]
        selection: SyncSelectionArgs,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(
            long,
            value_enum,
            help = "Managed-directory capability profile for direct paths"
        )]
        profile: Option<ManagedDirectoryProfileArg>,
        #[arg(
            long,
            default_value_t = 4,
            help = "Maximum compare-and-swap reconciliation attempts"
        )]
        max_retries: usize,
        #[arg(
            long,
            default_value_t = 300,
            value_parser = clap::value_parser!(u64).range(1..),
            help = "Maximum seconds allowed for any Git or Git LFS subprocess"
        )]
        git_timeout_seconds: u64,
        #[arg(
            long,
            help = "Inspect and plan without creating refs, objects, or files"
        )]
        dry_run: bool,
        #[arg(
            long,
            conflicts_with_all = ["dry_run", "profile", "max_retries", "git_timeout_seconds", "remote"],
            help = "Ask the running daemon to queue one retained sync job per selected registered wiki and return without waiting; never runs here",
            long_help = "Ask the running daemon to queue one retained sync job per selected registered wiki (the named wiki, `--group`, `--all`, or the registered vault at the selected path), grouped under one aggregate job, and return without waiting for them. The jobs run in the daemon with each registration's stored permission profile and sync settings, so `--permissions` and the run-tuning flags are refused. Nothing runs in this process: without a running daemon the command fails instead of syncing directly. `vulcan daemon status` shows the jobs' progress."
        )]
        queue: bool,
    },
    #[command(
        about = "Bring registered wikis up to date before working in them",
        long_about = "Tell the daemon that someone is about to work in the selected registered wikis (the named wiki, `--group`, `--all`, or the registered vault at the selected path). The daemon syncs each Git wiki unless a sync is already queued or running or started in the last 30 seconds, and its polling returns to the shortest interval. The command then waits up to `--wait-seconds` for those syncs and reports each wiki's state, including a paused branch and how to continue. Without a running daemon it runs the syncs directly. Agent session hooks and editor integrations call it; it always exits successfully unless the selection is invalid, so a hook never blocks a session."
    )]
    Refresh {
        #[command(flatten)]
        selection: SyncSelectionArgs,
        #[arg(
            long,
            default_value_t = 15,
            help = "Seconds to wait for queued syncs to finish; 0 returns at once"
        )]
        wait_seconds: u64,
    },
    #[command(about = "Inspect synchronization state without changing it")]
    Status {
        #[command(flatten)]
        selection: SyncSelectionArgs,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(
            long,
            value_enum,
            help = "Managed-directory capability profile for direct paths"
        )]
        profile: Option<ManagedDirectoryProfileArg>,
    },
    #[command(about = "Install an energy-aware Android/Termux periodic sync job")]
    TermuxInstall {
        #[arg(help = "Registered Android-shared wiki ID")]
        wiki: String,
        #[arg(
            long,
            default_value_t = 60,
            help = "Approximate Android job interval in minutes (minimum 15)"
        )]
        period_minutes: u32,
        #[arg(long, value_enum, default_value_t, help = "Required network type")]
        network: TermuxNetworkArg,
        #[arg(long, help = "Run only while the device is charging")]
        charging: bool,
        #[arg(long, help = "Permit execution while Android reports a low battery")]
        allow_low_battery: bool,
        #[arg(long, help = "Do not retain the Android job across reboots")]
        no_persist: bool,
        #[arg(
            long,
            value_enum,
            default_value = "immediate",
            help = "Network failure notices: immediate, ignore, count, or duration"
        )]
        network_notification_mode: NetworkNotificationModeArg,
        #[arg(
            long,
            default_value_t = 3,
            help = "Notify after this many consecutive network failures"
        )]
        network_failure_count: u32,
        #[arg(
            long,
            default_value_t = 15,
            help = "Notify after this many minutes of observed network failures"
        )]
        network_failure_minutes: u32,
        #[arg(long, help = "Override the stable positive Android JobScheduler ID")]
        job_id: Option<u32>,
        #[arg(
            long,
            help = "Report the script and scheduler call without changing Android"
        )]
        dry_run: bool,
    },
    #[command(about = "Remove a managed Android/Termux periodic sync job")]
    TermuxUninstall {
        #[arg(help = "Registered Android-shared wiki ID")]
        wiki: String,
        #[arg(long, help = "Report the cancellation without changing Android")]
        dry_run: bool,
    },
    #[command(
        about = "Show recent sync failures with their error text",
        after_help = "Notes:\n  The daemon and `vulcan sync run` (including Termux jobs) record every failed,\n  conflicted, or paused sync in a device-local log under the Vulcan state\n  directory: the newest 500, with credentials redacted. Notifications show one\n  line of it; this shows the whole error, newest first. --limit caps the count\n  (default 10).\n\nExamples:\n  vulcan sync failures\n  vulcan sync failures saga\n  vulcan sync failures --job 01m8ksem1k7vpnhrf1ygzv7saa\n  vulcan sync failures saga --limit 1 --summary"
    )]
    Failures {
        #[arg(help = "Registered wiki ID; omit for every wiki")]
        wiki: Option<String>,
        #[arg(long, value_name = "ID", help = "Only the failure of this sync job")]
        job: Option<String>,
        #[arg(
            long,
            help = "Print one redacted summary line per failure, as notifications show it"
        )]
        summary: bool,
    },
    #[command(about = "List actionable sync conflicts or inspect one retained record")]
    Conflicts {
        #[arg(help = "Immutable conflict ID; omit to list conflicts")]
        conflict_id: Option<String>,
        #[arg(
            long,
            default_value_t = 0,
            help = "Zero-based path offset for paged conflict detail"
        )]
        path_offset: usize,
        #[arg(
            long,
            value_name = "COUNT",
            help = "Return at most this many paths (1-256) with explicit page metadata"
        )]
        path_limit: Option<usize>,
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
    },
    #[command(
        about = "Move long-closed conflicts into the compact conflict archive",
        long_about = "Move conflicts that were resolved or superseded at least --older-than-days ago into the per-repository conflict archive (refs/vulcan/conflict-archive). Archived conflicts stay readable with `vulcan sync conflicts <id>`. `--include-open` also archives conflicts still open: records left by the removed whole-worktree sync, which nothing can resolve any more. Read them first (`vulcan sync conflicts <id>` shows the preserved sides) and restore anything you need by hand."
    )]
    ConflictsArchive {
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[arg(
            long,
            default_value_t = 30,
            value_name = "DAYS",
            help = "Archive conflicts closed at least this many days ago"
        )]
        older_than_days: u64,
        #[arg(
            long,
            help = "Also archive open conflicts left by the removed whole-worktree sync"
        )]
        include_open: bool,
        #[arg(
            long,
            help = "List the conflicts that would move without changing anything"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Stop syncing Obsidian's per-device layout files",
        long_about = "Add `.gitignore` entries for files Obsidian keeps per device (`.obsidian/workspace.json`, `.obsidian/workspace-mobile.json`) unless a shared `.gitignore` already ignores them. Sync carries only commits: commit the `.gitignore` and untrack the files (`git rm --cached`) so other devices stop sharing them; every device keeps its own copy. `vulcan sync doctor` warns while such files are synced."
    )]
    IgnoreDeviceFiles {
        #[arg(long, help = "Optional registered wiki ID")]
        wiki: Option<String>,
        #[arg(long, help = "Report the entries that would be added without writing")]
        dry_run: bool,
    },
    #[command(about = "Diagnose Git synchronization without changing it")]
    Doctor {
        #[arg(help = "Optional registered wiki ID; omit to use the selected vault path")]
        wiki: Option<String>,
        #[command(flatten)]
        target: SyncTargetArgs,
        #[arg(
            long,
            value_enum,
            help = "Managed-directory capability profile for direct paths"
        )]
        profile: Option<ManagedDirectoryProfileArg>,
        #[arg(
            long,
            help = "Apply the deterministic repairs for the reported warnings (today: ignore per-device Obsidian files)"
        )]
        fix: bool,
        #[arg(long, requires = "fix", help = "Report the repairs --fix would apply")]
        dry_run: bool,
    },
    #[command(about = "Pause automatic sync for a registered wiki")]
    Pause {
        #[arg(help = "Registered wiki ID; omit to use the selected registered vault path")]
        wiki: Option<String>,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
    #[command(about = "Resume automatic sync for a registered wiki")]
    Resume {
        #[arg(help = "Registered wiki ID; omit to use the selected registered vault path")]
        wiki: Option<String>,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DaemonCommand {
    #[command(
        about = "Compare daemon.toml with this device and show what apply would do",
        long_about = "Compare the declarative device configuration in daemon.toml with this device: stored identities, vault directories (and which `source` URLs apply would clone), named remotes and their ceiling profiles, the daemon service, a running daemon started with an older configuration or executable, and undeclared Vulcan state (drift: identities, scan state, API tokens, remote OAuth state). Each item is `ok`, `create`, `update`, `clone`, `drift`, `skip`, or `error`. Writes nothing. Exits 0 when apply would change nothing, 2 when changes are pending, and 1 on an error. Drift counts as pending only with `--prune`."
    )]
    Plan {
        #[arg(
            long,
            help = "Plan this file instead of the installed daemon.toml, for review before copying it there"
        )]
        file: Option<PathBuf>,
        #[arg(
            long,
            help = "Count undeclared state as pending changes, as `apply --prune` would remove it"
        )]
        prune: bool,
        #[arg(
            long,
            help = "Leave the daemon service and process alone, for containers or manual supervision"
        )]
        no_service: bool,
    },
    #[command(
        about = "Make this device match daemon.toml",
        long_about = "Make this device match daemon.toml in one step: validate the whole file (any error stops before a change), store identities for new vaults and remotes, clone each declared vault whose path is missing from its `source`, install the native daemon service when it is missing, and restart the daemon when it runs an older configuration or executable (or start it). With `--prune`, also remove drift: identities, scan state and API tokens of undeclared vaults, and OAuth keys and grants of undeclared remotes. The remote of a vault that opts in to serve it is kept even while the vault is missing or its [mcp_remote] is broken, so the device never forgets the IndieAuth identity it accepted. Working trees and Git directories are never deleted. `--dry-run` prints the plan and changes nothing. Running it twice leaves nothing to do the second time. A restart goes through the native service; on Linux, apply refuses when systemd runs a `vulcan-daemon.service` other than the one this configuration directory writes (another `XDG_CONFIG_HOME`), since restarting would act on that other daemon: use `--no-service` there."
    )]
    Apply {
        #[arg(
            long,
            help = "Check another file instead of the installed daemon.toml; implies --dry-run, since apply only acts on the installed file"
        )]
        file: Option<PathBuf>,
        #[arg(long, help = "Print the plan without changing anything")]
        dry_run: bool,
        #[arg(long, help = "Also remove undeclared Vulcan state listed as drift")]
        prune: bool,
        #[arg(
            long,
            help = "Leave the daemon service and process alone, for containers, manual supervision, or a configuration under another XDG_CONFIG_HOME"
        )]
        no_service: bool,
        #[arg(
            long = "accept-remote",
            value_name = "ID",
            help = "Accept the IndieAuth identity a vault's [mcp_remote] now asks for on this device (repeatable)"
        )]
        accept_remote: Vec<String>,
    },
    #[command(about = "Install and start the native per-user daemon service")]
    Install {
        #[arg(
            long,
            help = "Report the native service plan without changing the system"
        )]
        dry_run: bool,
    },
    #[command(about = "Stop and remove the native per-user daemon service")]
    Uninstall {
        #[arg(
            long,
            help = "Report the native removal plan without changing the system"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Start the multi-wiki synchronization daemon",
        after_help = DAEMON_START_AFTER_HELP
    )]
    Start {
        #[arg(
            long,
            conflicts_with = "child",
            help = "Run as a background child process"
        )]
        detach: bool,
        #[arg(
            long,
            hide = true,
            conflicts_with = "detach",
            help = "Internal detached-child entrypoint"
        )]
        child: bool,
    },
    #[command(about = "Probe the running daemon and report its state")]
    Status,
    #[command(about = "Show the latest daemon conflict-worker pass")]
    ConflictStatus,
    #[command(about = "Show each registered vault's batched auto-commit state")]
    AutoCommitStatus,
    #[command(about = "Show configured notification sinks and pending deliveries")]
    AlertStatus,
    #[command(about = "Show the Telegram chat bot's state and rejected senders")]
    BotStatus,
    #[command(about = "Run final syncs and request graceful daemon shutdown")]
    Stop,
    #[command(about = "Show local companion connection details")]
    Companion {
        #[command(subcommand)]
        command: Option<DaemonCompanionCommand>,
        #[arg(
            long,
            help = "Include the bearer token for explicit transfer into device-local client storage"
        )]
        reveal_token: bool,
    },
    #[command(about = "Inspect or change device-local daemon configuration")]
    Config {
        #[command(subcommand)]
        command: DaemonConfigCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DaemonCompanionCommand {
    #[command(about = "Install or update the bundled Obsidian companion in a registered vault")]
    Install {
        #[arg(help = "Registered wiki ID; inferred from the selected vault when omitted")]
        wiki: Option<String>,
        #[arg(long, help = "Report files that would change without writing them")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DaemonConfigCommand {
    #[command(about = "Show non-secret daemon configuration")]
    Show,
    #[command(about = "Set the loopback daemon listen address")]
    SetBind {
        #[arg(help = "Loopback socket address, for example 127.0.0.1:3210")]
        bind: String,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Set the network and power conditions the daemon's own sync cycles wait for",
        after_help = "Notes:\n  Applies to syncs the daemon starts itself: periodic polls, file changes,\n  remote notifications, and resume after sleep. `vulcan sync run`, queued\n  requests, recovery, and the final sync at shutdown always run.\n  A held-back cycle is reported as paused with the reason and is tried again at\n  the next poll or change; nothing is lost, since every cycle captures the\n  whole working tree. Run without flags to remove all conditions (the default).\n  Android/Termux jobs use the conditions given to `vulcan sync termux-install`,\n  which Android enforces, and are unaffected."
    )]
    SetAutomaticSync {
        #[arg(
            long,
            value_enum,
            default_value = "any",
            help = "Network the daemon's sync cycles need"
        )]
        network: UpdateNetworkArg,
        #[arg(
            long,
            value_enum,
            default_value = "any",
            help = "Power state the daemon's sync cycles need"
        )]
        power: AutomaticSyncPowerArg,
        #[arg(
            long,
            help = "Hold back a cycle when a required network or power reading is unavailable"
        )]
        defer_on_unknown: bool,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Configure a daemon-owned OpenAI-compatible agent")]
    SetAgent {
        #[arg(value_enum, help = "Agent workflow to configure")]
        kind: DaemonAgentKindArg,
        #[arg(long, help = "OpenAI-compatible base URL")]
        base_url: String,
        #[arg(long, help = "Explicit provider model identifier")]
        model: String,
        #[arg(long, help = "Environment variable containing the API key")]
        api_key_env: Option<String>,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Remove a daemon-owned agent configuration")]
    ClearAgent {
        #[arg(value_enum, help = "Agent workflow to clear")]
        kind: DaemonAgentKindArg,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Let the resolution agent replay paused branches of these wikis",
        long_about = "Let the daemon conflict worker replay a branch whose guarded rebase stopped on a conflict: it rebases the local commits onto the upstream in a scratch worktree, asks the resolution agent for each conflicted commit, and moves the branch only if every commit replays cleanly. Requires a configured resolution agent and `sync.branch_pull = \"guarded-rebase\"` (or `rebase`) in the vault."
    )]
    SetConflictWorker {
        #[arg(
            long,
            required = true,
            help = "Registered wiki ID; repeat for each wiki"
        )]
        wiki: Vec<String>,
        #[arg(
            long,
            default_value_t = 30,
            help = "Low-frequency daemon poll interval"
        )]
        poll_seconds: u64,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Disable the daemon conflict-resolution worker")]
    ClearConflictWorker {
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(
        about = "Let batched auto-commits of these wikis use the semantic agent",
        long_about = "Let batched auto-commits of these wikis send their changes to the daemon's semantic agent for grouping and commit messages. A vault asks for this with `[git] batch_messages = \"agent\"`; this device-local consent is also required, so a synced vault setting cannot send content to a provider by itself. Replaces any earlier list."
    )]
    SetAutoCommitAgent {
        #[arg(
            long,
            required = true,
            help = "Registered wiki ID; repeat for each wiki"
        )]
        wiki: Vec<String>,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Stop batched auto-commits from using the semantic agent")]
    ClearAutoCommitAgent {
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(about = "Configure daemon-owned operational notifications")]
    SetNotifications {
        #[arg(
            long,
            action = clap::ArgAction::Set,
            help = "Enable or disable native desktop notifications (true or false)"
        )]
        desktop: Option<bool>,
        #[arg(
            long,
            value_enum,
            help = "When network failures notify any sink (desktop, Telegram, webhooks, commands): immediate, ignore, count, or duration (default, 15 minutes)"
        )]
        network_mode: Option<NetworkNotificationModeArg>,
        #[arg(
            long,
            help = "Notify after this many consecutive failed network jobs (2–100)"
        )]
        network_count: Option<u32>,
        #[arg(
            long,
            help = "Notify after this many minutes of network failure (1–1440)"
        )]
        network_minutes: Option<u32>,
        #[arg(
            long,
            help = "Notify of a self-healing sync problem (busy tree, lost push race) once it lasts this many minutes over two failing cycles (1–1440, default 15)"
        )]
        transient_minutes: Option<u32>,
        #[arg(
            long,
            action = clap::ArgAction::Set,
            help = "Remind daily of notified sync problems still open (true or false, default true)"
        )]
        reminders: Option<bool>,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Add or replace an HTTPS notification webhook")]
    SetNotificationWebhook {
        #[arg(help = "Stable sink name")]
        name: String,
        #[arg(long, help = "HTTPS endpoint or loopback HTTP endpoint")]
        url: String,
        #[arg(
            long,
            value_enum,
            default_value_t = DaemonWebhookFormatArg::Json,
            help = "Delivery encoding for the webhook"
        )]
        format: DaemonWebhookFormatArg,
        #[arg(long, help = "Environment variable containing a bearer token")]
        token_env: Option<String>,
        #[arg(
            long,
            help = "Environment variable containing a secret that signs each delivery (Vulcan-Signature header)"
        )]
        secret_env: Option<String>,
        #[arg(
            long = "event",
            value_enum,
            help = "Event to deliver; repeat for several (default: sync)"
        )]
        events: Vec<NotificationEventArg>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Deliver this agent-hub person's posts (adds the hub event); vaults opt in with delivery = [\"webhook:<sink>\"]"
        )]
        hub_human: Option<String>,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Add or replace a shell-free local notification adapter")]
    SetNotificationCommand {
        #[arg(help = "Stable sink name")]
        name: String,
        #[arg(long, help = "Absolute adapter executable path")]
        program: PathBuf,
        #[arg(
            long = "arg",
            allow_hyphen_values = true,
            help = "Literal adapter argument; repeat in order (JSON event is written to stdin)"
        )]
        args: Vec<String>,
        #[arg(
            long = "event",
            value_enum,
            help = "Event to deliver; repeat for several (default: sync)"
        )]
        events: Vec<NotificationEventArg>,
        #[arg(
            long,
            help = "Validate and report without writing daemon configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "Remove a named webhook or command notification sink")]
    RemoveNotificationSink {
        #[arg(help = "Stable sink name")]
        name: String,
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(
        about = "Enable the Telegram chat bot on this device",
        after_help = "Notes:\n  The token is never stored in configuration: put it in the named variable,\n  for example in ~/.config/vulcan/daemon.env. Only one device may run a given\n  bot. Allow users with `set-bot-user`; everyone else gets no reply.\n  Existing users are kept."
    )]
    SetTelegramBot {
        #[arg(
            long,
            default_value = "VULCAN_TELEGRAM_BOT_TOKEN",
            help = "Environment variable holding the bot token"
        )]
        token_env: String,
        #[arg(long, help = "Bot API base URL (HTTPS, or loopback HTTP for testing)")]
        api_base: Option<String>,
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(about = "Disable the Telegram chat bot and forget its users")]
    ClearTelegramBot {
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(
        about = "Transcribe voice messages sent to the chat bot",
        after_help = "Notes:\n  Voice messages are sent to an OpenAI-compatible /audio/transcriptions endpoint,\n  for example https://api.openai.com/v1 with model whisper-1, or a local server.\n  The API key is never stored in configuration: put it in the named variable,\n  for example in ~/.config/vulcan/daemon.env. Takes effect without a restart."
    )]
    SetTranscription {
        #[arg(
            long,
            help = "API base URL including the version, e.g. https://api.openai.com/v1"
        )]
        base_url: String,
        #[arg(long, help = "Model name, e.g. whisper-1")]
        model: String,
        #[arg(
            long,
            help = "Environment variable holding the API key; omit for no authentication"
        )]
        api_key_env: Option<String>,
        #[arg(long, help = "ISO-639-1 language hint, e.g. de; detected when omitted")]
        language: Option<String>,
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(about = "Stop transcribing voice messages")]
    ClearTranscription {
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(
        about = "Allow a Telegram user to use the chat bot, or change their access",
        after_help = "Notes:\n  The profile is resolved from built-in and device-local profiles and must stay\n  within each vault registration's permissions profile. Find your numeric id by\n  messaging the bot and running `vulcan daemon bot-status`."
    )]
    SetBotUser {
        #[arg(help = "Numeric Telegram user id")]
        telegram_id: i64,
        #[arg(
            long = "wiki",
            required = true,
            help = "Registered wiki ID the user may use; repeat for each wiki"
        )]
        wiki: Vec<String>,
        #[arg(long, help = "Wiki selected until the user switches with /vault")]
        default_wiki: Option<String>,
        #[arg(
            long,
            default_value = "readonly",
            help = "Permission profile the user's commands run with"
        )]
        profile: String,
        #[arg(long, help = "Send this user due reminders from these wikis")]
        reminders: bool,
        #[arg(
            long,
            help = "Send this user sync failure, conflict, and pause alerts for these wikis"
        )]
        alerts: bool,
        #[arg(
            long,
            value_name = "HH:MM",
            help = "Send this user a daily digest of open tasks and reminders at this time"
        )]
        digest: Option<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "The agent hub person ([hub.humans.<name>]) this user is: deliver their hub posts and post replies as them"
        )]
        hub_human: Option<String>,
        #[arg(
            long,
            value_name = "HH:MM-HH:MM",
            help = "Deliver hub posts without a notification in these hours (device time), except urgent ones"
        )]
        quiet_hours: Option<String>,
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
    #[command(about = "Remove a Telegram user from the chat bot allowlist")]
    RemoveBotUser {
        #[arg(help = "Numeric Telegram user id")]
        telegram_id: i64,
        #[arg(long, help = "Report without writing daemon configuration")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DaemonAgentKindArg {
    Resolution,
    Semantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum NotificationEventArg {
    /// Sync failures, conflicts, and pauses.
    Sync,
    /// Live integration route runs that completed.
    IntegrationRouteCompleted,
    /// Live integration route runs that failed or were interrupted.
    IntegrationRouteFailed,
    /// Agent-hub posts for the sink's hub person (webhooks only).
    Hub,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum DaemonWebhookFormatArg {
    #[default]
    Json,
    Ntfy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClonePlatformArg {
    Native,
    AndroidShared,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ManagedDirectoryProfileArg {
    #[default]
    Knowledge,
    FilesOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum VaultCommand {
    #[command(
        about = "Clone a Git remote and register it as a vault",
        after_help = VAULT_CLONE_AFTER_HELP
    )]
    Clone {
        #[arg(help = "Git remote URL or local repository path")]
        remote: String,
        #[arg(help = "New worktree directory to create")]
        path: PathBuf,
        #[arg(
            long,
            help = "Device-local vault ID (lowercase, digits, `-`/`_`, max 64 chars); defaults to the destination name"
        )]
        id: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t,
            help = "Managed-directory capability profile"
        )]
        profile: ManagedDirectoryProfileArg,
        #[arg(long, action = ArgAction::Append, help = "Add the vault to a local group")]
        group: Vec<String>,
        #[arg(long, help = "Create Git metadata in this separate directory")]
        git_dir: Option<PathBuf>,
        #[arg(
            long,
            value_enum,
            default_value_t = ClonePlatformArg::Native,
            help = "Filesystem policy: native or android-shared"
        )]
        platform: ClonePlatformArg,
        #[arg(long, help = "Permission profile used by future daemon requests")]
        permissions_profile: Option<String>,
        #[arg(
            long,
            help = "Skip device-key enrollment (treat the transport policy as ambient) for this run"
        )]
        no_device_key: bool,
        #[arg(
            long,
            help = "Keep syncing Obsidian's per-device workspace files instead of adding them to the vault's .gitignore"
        )]
        keep_device_files: bool,
        #[arg(
            long,
            help = "Permit an interactive forge login when enrolling (otherwise only on a terminal when the forge allows it)"
        )]
        login: bool,
        #[arg(long, help = "Validate and report without cloning or registering")]
        dry_run: bool,
    },
    #[command(about = "Safely recreate a registered missing detached Git directory")]
    RecoverGit {
        #[arg(help = "Registered vault ID")]
        id: String,
        #[arg(help = "Git remote URL or local repository path used to repopulate remote refs")]
        remote: String,
        #[arg(
            long,
            help = "Validate the stale pointer and report recovery risk without mutation"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Register an existing local vault so sync and the daemon can use it",
        after_help = VAULT_ADD_AFTER_HELP
    )]
    Add {
        #[arg(help = "Device-local vault ID (lowercase, digits, `-`/`_`, max 64 chars)")]
        id: String,
        #[arg(help = "Existing vault directory to register")]
        path: PathBuf,
        #[arg(long, value_enum, default_value_t = ManagedDirectoryProfileArg::Knowledge, help = "Managed-directory capability profile")]
        profile: ManagedDirectoryProfileArg,
        #[arg(long, action = ArgAction::Append, help = "Add the vault to a local group")]
        group: Vec<String>,
        #[arg(long, help = "Optional detached Git directory for this device")]
        git_dir: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "git_dir",
            help = "Create a Git repository at the path first when it is not inside one"
        )]
        git_init: bool,
        #[arg(long, help = "Permission profile used by future daemon requests")]
        permissions_profile: Option<String>,
        #[arg(
            long,
            conflicts_with = "no_sync",
            help = "Configured file-tree sync backend (defaults to git for a Git repository, otherwise none)"
        )]
        sync_backend: Option<String>,
        #[arg(
            long,
            conflicts_with = "sync_backend",
            help = "Register without a file-tree sync backend"
        )]
        no_sync: bool,
        #[arg(
            long,
            help = "Skip device-key enrollment (treat the transport policy as ambient) for this run"
        )]
        no_device_key: bool,
        #[arg(
            long,
            help = "Keep syncing Obsidian's per-device workspace files instead of adding them to the vault's .gitignore"
        )]
        keep_device_files: bool,
        #[arg(
            long,
            help = "Permit an interactive forge login when enrolling (otherwise only on a terminal when the forge allows it)"
        )]
        login: bool,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
    #[command(
        about = "List the vaults registered on this device, with their sync and health status",
        after_help = "Health:\n  Each vault reports `health.state`, what most needs attention, most urgent first:\n  missing (directory gone), unindexed (no cache; run `vulcan scan`), conflicted\n  (preserved sync conflicts; `vulcan sync conflicts`), recovery_required (an\n  interrupted sync), paused, failing (last sync or the daemon's last scan\n  failed), offline (remote unreachable), syncing, or healthy. It also carries the\n  conflict count, the last sync attempt, and the daemon's cache state.\n  Without a running daemon, health comes from the sync ledger and records on\n  this device; `daemon_running` says which."
    )]
    List {
        #[arg(long, help = "Only list vaults in this local group")]
        group: Option<String>,
    },
    #[command(
        about = "Find vaults in scan directories that are not registered yet",
        after_help = VAULT_DISCOVER_AFTER_HELP
    )]
    Discover {
        #[arg(help = "Directories to scan; defaults to the remembered scan directories")]
        dirs: Vec<PathBuf>,
    },
    #[command(
        subcommand,
        name = "scan-dir",
        about = "Remember directories for `vulcan vault discover` to scan"
    )]
    ScanDir(VaultScanDirCommand),
    #[command(
        about = "Show everything this device knows about one registered vault",
        after_help = "Health is reported as by `vulcan vault list`."
    )]
    Show {
        #[arg(help = "Registered vault ID")]
        id: String,
    },
    #[command(
        about = "Enroll a vault with this device's key: authorize it, bind the transport, and register (idempotent)",
        long_about = "Take a vault from reachable-some-way to bound to this installation's device key, or report exactly what is missing. Steps: check the transport policy, ensure the device identity, probe whether the remote accepts the device key, authorize it through the forge when this machine holds the authority (an OAuth login or API token), then bind the transport (including core.sshCommand for plain git) and publish this device's registration. It never binds a key the remote has not accepted, never asks a question, and is safe to re-run. When authority is missing it stops as `pending` with the exact next steps and still exits successfully."
    )]
    Enroll {
        #[arg(help = "Registered vault ID")]
        id: Option<String>,
        #[arg(
            long,
            conflicts_with = "id",
            help = "Enroll every registered Git vault; each has its own result"
        )]
        all_wikis: bool,
        #[arg(
            long,
            help = "Permit an interactive forge login (otherwise only when attached to a terminal and the forge allows it)"
        )]
        login: bool,
        #[arg(
            long,
            help = "Skip device-key enrollment for this run (treat the policy as ambient)"
        )]
        no_device_key: bool,
        #[arg(
            long,
            conflicts_with = "no_device_key",
            help = "Switch an HTTPS remote on a forge to its SSH address (git@host:owner/repo) once the device key works there"
        )]
        switch_to_ssh: bool,
        #[arg(
            long,
            default_value = "origin",
            help = "Git remote the vault syncs with"
        )]
        remote: String,
        #[arg(
            long,
            help = "Probe and report what would happen without changing anything"
        )]
        dry_run: bool,
    },
    #[command(about = "Update a registered vault's device-local settings")]
    Set {
        #[arg(help = "Registered vault ID")]
        id: String,
        #[arg(long, value_enum, help = "Managed-directory capability profile")]
        profile: Option<ManagedDirectoryProfileArg>,
        #[arg(long, action = ArgAction::Append, help = "Add the vault to a local group")]
        group: Vec<String>,
        #[arg(long, action = ArgAction::Append, help = "Remove the vault from a local group")]
        remove_group: Vec<String>,
        #[arg(
            long,
            conflicts_with = "clear_permissions_profile",
            help = "Set the daemon permission profile"
        )]
        permissions_profile: Option<String>,
        #[arg(
            long,
            conflicts_with = "permissions_profile",
            help = "Remove the daemon permission-profile override"
        )]
        clear_permissions_profile: bool,
        #[arg(
            long,
            value_name = "BIND",
            conflicts_with = "no_serve_remote",
            help = "Serve the MCP remote the vault describes in its [mcp_remote], listening on this address (such as 0.0.0.0:8765)"
        )]
        serve_remote: Option<String>,
        #[arg(
            long,
            conflicts_with = "serve_remote",
            help = "Stop serving the vault's own MCP remote on this device"
        )]
        no_serve_remote: bool,
        #[arg(
            long,
            value_name = "BACKEND",
            conflicts_with = "no_sync",
            help = "Sync the vault with this file-tree backend (git)"
        )]
        sync_backend: Option<String>,
        #[arg(
            long,
            conflicts_with = "sync_backend",
            help = "Stop syncing the vault with Vulcan, for a directory another tool such as Syncthing replicates"
        )]
        no_sync: bool,
        #[arg(
            long,
            value_name = "PATH",
            help = "The directory the vault moved to; its ID, identities, and transport binding move with it"
        )]
        path: Option<PathBuf>,
        #[arg(
            long = "id",
            value_name = "NEW_ID",
            help = "Rename the vault, keeping its tokens, remote keys, and grants"
        )]
        new_id: Option<String>,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
    #[command(
        about = "Unregister a vault without deleting any files",
        long_about = "Unregister a vault without deleting any files. Its generated identities stay on this device, so `vulcan vault add` with the same ID restores its API tokens and its MCP remote's signing keys and grants; `vulcan daemon plan` lists them as drift until `vulcan daemon apply --prune` or `--forget` discards them."
    )]
    Remove {
        #[arg(help = "Registered vault ID")]
        id: String,
        #[arg(
            long,
            help = "Also discard the vault's generated identities, which orphans its API tokens and its MCP remote's keys and grants"
        )]
        forget: bool,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
    #[command(
        subcommand,
        about = "Manage API tokens for the daemon REST API",
        long_about = "Manage per-vault API tokens for the daemon REST API. A token reaches only its own vault's REST routes, under the registration's permission profile, and never sync administration. Tokens are stored hashed outside vault content; the secret is shown once, at creation."
    )]
    Token(VaultTokenCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum HubCommand {
    #[command(about = "List the topics you may read")]
    Topics {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
    },
    #[command(about = "List the roles you may post to (`@<role>`), with what each is for")]
    Roles {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
    },
    #[command(
        about = "Answer an ask: `<ask> <answer>`, a button label or a text (or `<thread> <post> <choice>` as before)"
    )]
    Answer {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(
            long,
            conflicts_with = "retract",
            help = "Answer with this text (a question's answer, or `other:` for a decision)"
        )]
        text: Option<String>,
        #[arg(long, help = "Take your answer back (within 5 seconds)")]
        retract: bool,
        #[arg(
            required = true,
            num_args = 1..=3,
            value_name = "ASK [ANSWER]",
            help = "The ask's id and the answer; or the legacy thread, post and choice"
        )]
        args: Vec<String>,
    },
    #[command(about = "Ask a person, role or grant something and wait for the answer")]
    Ask {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(help = "`human:<name>`, `@<role>` or `grant:<name>`")]
        to: String,
        #[arg(long = "type", value_name = "TYPE", value_parser = ["permission", "decision", "question", "review", "ack"], help = "What kind of answer you need")]
        kind: String,
        #[arg(long, help = "One line: what you need")]
        title: String,
        #[arg(
            long = "choice",
            value_name = "LABEL",
            help = "A decision's choice (repeatable, 2–4)"
        )]
        choices: Vec<String>,
        #[arg(long, help = "A permission ask's action")]
        action: Option<String>,
        #[arg(
            long = "scope-target",
            requires = "action",
            help = "What the action applies to"
        )]
        scope_target: Option<String>,
        #[arg(long, requires = "action", help = "What the action costs")]
        cost: Option<String>,
        #[arg(
            long,
            value_name = "TIME|DURATION",
            help = "RFC 3339 time or a duration such as 2h (default 7 days, at most 30)"
        )]
        deadline: Option<String>,
        #[arg(long, help = "Another address woken when the ask settles")]
        notify: Option<String>,
        #[arg(
            long,
            help = "Ask in this thread instead of starting a new one for <TO>"
        )]
        thread: Option<String>,
        #[arg(
            long,
            conflicts_with = "thread",
            help = "The new thread's project (one the hub lists, if it lists any)"
        )]
        project: Option<String>,
        #[arg(
            long = "thread-type",
            value_name = "TYPE",
            conflicts_with = "thread",
            help = "The new thread's type, one of the hub's thread types (default chat)"
        )]
        thread_type: Option<String>,
        #[arg(long, value_parser = ["normal", "high", "urgent"], help = "Urgency")]
        priority: Option<String>,
        #[arg(
            long,
            help = "Repeating an ask with the same key and arguments returns the first ask"
        )]
        idempotency_key: Option<String>,
        #[arg(
            long,
            conflicts_with = "body",
            help = "Read the body from this file (`-` for standard input)"
        )]
        file: Option<PathBuf>,
        #[arg(help = "Markdown body (default: the title)")]
        body: Option<String>,
    },
    #[command(
        about = "List asks waiting for you, or your own; show, withdraw, forward or close one"
    )]
    Asks {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(long, help = "List your own asks instead of those waiting for you")]
        mine: bool,
        #[command(subcommand)]
        action: Option<HubAskAction>,
    },
    #[command(about = "List what you may post to: roles, topics and people")]
    Addresses {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
    },
    #[command(about = "Count unread messages, questions waiting on you and your scheduled posts")]
    Summary {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
    },
    #[command(about = "Show unread hub messages for you, oldest first")]
    Inbox {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(
            long,
            conflicts_with = "mark_read_through",
            help = "Group unread messages by thread, newest first, marking nothing read; --limit counts threads"
        )]
        by_thread: bool,
        #[arg(
            long,
            value_name = "POSITION",
            help = "Mark everything up to this position read first (the next_position of an earlier call)"
        )]
        mark_read_through: Option<u64>,
        #[arg(
            long,
            conflicts_with_all = ["mark_read_through", "by_thread"],
            help = "List what waits on your reply, read or not: open posts that expect a reply from you and the asks you may answer; marks nothing read"
        )]
        expects_reply: bool,
        #[arg(long, default_value_t = 20, help = "Most messages to show (1 to 100)")]
        limit: usize,
    },
    #[command(about = "Start a thread or reply in one")]
    Post {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(
            long,
            conflicts_with = "thread",
            required_unless_present = "thread",
            help = "Start a thread: `topic:<name>`, `@<role>`, `human:<name>`, `grant:<name>` or `session:<label>/<grant>`"
        )]
        to: Option<String>,
        #[arg(long, help = "Reply in this thread")]
        thread: Option<String>,
        #[arg(long, help = "A kind the hub declares (default `message`)")]
        kind: Option<String>,
        #[arg(
            long,
            help = "Thread title when starting one (default: the body's first line)"
        )]
        title: Option<String>,
        #[arg(long, help = "Ask for an answer")]
        expects_reply: bool,
        #[arg(long, value_parser = ["low", "normal", "high", "urgent"], help = "Priority")]
        priority: Option<String>,
        #[arg(long, help = "A post id in the same thread")]
        reply_to: Option<String>,
        #[arg(long, conflicts_with = "reopen", help = "Resolve the thread")]
        resolve: bool,
        #[arg(long, help = "Reopen the thread")]
        reopen: bool,
        #[arg(
            long = "ref",
            value_name = "REF",
            help = "A reference such as `request:<id>` (repeatable)"
        )]
        refs: Vec<String>,
        #[arg(
            long = "attach",
            value_name = "PATH",
            help = "Upload this file and attach it (repeatable)"
        )]
        attach: Vec<PathBuf>,
        #[arg(
            long = "choice",
            value_name = "LABEL",
            requires = "expects_reply",
            help = "An answer people can tap, on a question (repeatable, at most 4; needs the profile's choices capability)"
        )]
        choices: Vec<String>,
        #[arg(
            long,
            help = "Repeating a post with the same key and arguments returns the first post"
        )]
        idempotency_key: Option<String>,
        #[arg(
            long,
            value_name = "TIME|DURATION",
            help = "Deliver later: an RFC 3339 time or a duration such as 2h (at most 30 days)"
        )]
        not_before: Option<String>,
        #[arg(
            long,
            value_name = "SLUG",
            help = "The task note the thread is about, by slug (its id property, else its file name)"
        )]
        task: Option<String>,
        #[arg(
            long,
            conflicts_with = "thread",
            help = "The new thread's project (one the hub lists, if it lists any)"
        )]
        project: Option<String>,
        #[arg(
            long = "type",
            value_name = "TYPE",
            conflicts_with = "thread",
            help = "The new thread's type, one of the hub's thread types (default chat)"
        )]
        thread_type: Option<String>,
        #[arg(
            long,
            conflicts_with = "body",
            help = "Read the body from this file (`-` for standard input)"
        )]
        file: Option<PathBuf>,
        #[arg(
            long,
            help = "Check the post and report what it would do without posting"
        )]
        dry_run: bool,
        #[arg(help = "Markdown body")]
        body: Option<String>,
    },
    #[command(about = "Read one thread, or list threads")]
    Thread {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(help = "Thread id to read; omit to list threads")]
        id: Option<String>,
        #[arg(
            long,
            requires = "id",
            conflicts_with = "after",
            value_name = "N",
            help = "Show only the thread's newest N posts"
        )]
        tail: Option<usize>,
        #[arg(long, conflicts_with = "id", help = "List threads in this topic")]
        topic: Option<String>,
        #[arg(long, conflicts_with = "id", value_parser = ["open", "resolved", "all"], default_value = "open", help = "Which threads to list")]
        state: String,
        #[arg(
            long,
            requires = "id",
            help = "Page a thread's posts after this position"
        )]
        after: Option<u64>,
        #[arg(
            long,
            conflicts_with = "id",
            help = "Page a thread list before this position"
        )]
        before: Option<u64>,
        #[arg(
            long,
            default_value_t = 20,
            help = "Most posts or threads to show (1 to 100)"
        )]
        limit: usize,
        #[arg(
            long,
            conflicts_with = "id",
            value_name = "NAME",
            help = "List threads of this project (`none` for threads without one)"
        )]
        project: Option<String>,
        #[arg(long, conflicts_with = "id", value_parser = ["only", "include"], help = "List archived threads only, or include them")]
        archived: Option<String>,
        #[arg(
            long = "set",
            value_name = "KEY=VALUE",
            requires = "id",
            conflicts_with_all = ["tail", "after"],
            help = "Change the thread: project=, type=, title=, archived=true|false or pinned=true|false; `null` clears (repeatable)"
        )]
        set: Vec<String>,
        #[arg(
            long,
            requires = "set",
            help = "Show what --set would change without changing it"
        )]
        dry_run: bool,
    },
    #[command(
        about = "List your delayed posts not yet delivered, or call one off",
        long_about = "Without --cancel, list the delayed posts (`post --not-before`) you sent that are not yet delivered, soonest first; operators see everyone's. --cancel <post id> calls one off before it is due. A post already delivered stays delivered."
    )]
    Scheduled {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(long, value_name = "POST_ID", help = "Call off this delayed post")]
        cancel: Option<String>,
        #[arg(
            long,
            requires = "cancel",
            help = "Show the post --cancel would call off without calling it off"
        )]
        dry_run: bool,
    },
    #[command(
        about = "Rebuild the hub's index from its stream",
        long_about = "Drop the device-local hub index and fold the whole stream again. The stream is authoritative; this only repairs a damaged or suspect index."
    )]
    Rebuild,
    #[command(
        about = "Choose what else reaches your inbox, or list your subscriptions",
        long_about = "Without terms, list your subscriptions. With --topic, --thread, --principal or --path, add one (or replace --id). Topic, thread and principal terms bring posts; path globs bring vault changes (`*` stays in one folder, `**` crosses folders). --remove drops one. --webhook registers a doorbell for your feed (hosts on [hub.webhooks] allowed_hosts only), --remove-webhook drops one."
    )]
    Subscribe {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(long, help = "Replace this subscription instead of adding one")]
        id: Option<String>,
        #[arg(
            long = "path",
            value_name = "GLOB",
            help = "Vault path glob whose changes reach your inbox, or `source:<name>` for a calendar or contact source"
        )]
        paths: Vec<String>,
        #[arg(
            long = "topic",
            value_name = "TOPIC",
            help = "Topic whose every post reaches your inbox"
        )]
        topics: Vec<String>,
        #[arg(
            long = "thread",
            value_name = "ID",
            help = "Thread whose every post reaches your inbox"
        )]
        threads: Vec<String>,
        #[arg(
            long = "principal",
            value_name = "ADDRESS",
            help = "Sender (`grant:`, `session:`, `human:`) whose posts reach your inbox"
        )]
        principals: Vec<String>,
        #[arg(long, value_name = "ID", conflicts_with_all = ["id", "paths", "topics", "threads", "principals"], help = "Drop this subscription")]
        remove: Option<String>,
        #[arg(
            long,
            value_name = "URL",
            requires = "webhook_secret_env",
            help = "Have the hub ring this HTTPS URL (a signed doorbell, no content) when something reaches your inbox; again to renew the lease"
        )]
        webhook: Option<String>,
        #[arg(
            long,
            value_name = "VAR",
            requires = "webhook",
            help = "Environment variable holding the webhook's shared secret (16 to 256 characters)"
        )]
        webhook_secret_env: Option<String>,
        #[arg(
            long,
            value_name = "DURATION",
            requires = "webhook",
            help = "The webhook's lease, such as 7d (default) or 36h; at most 30d"
        )]
        webhook_ttl: Option<String>,
        #[arg(long, value_name = "ID", help = "Drop this webhook of yours")]
        remove_webhook: Option<String>,
    },
    #[command(
        about = "Ask a hub for a service token an operator approves (hub pairing)",
        long_about = "Ask a named remote for a service token without OAuth (docs/design/hub-pairing.md): prints a code, which an operator of the vault enters on the web app's Pair page (`<endpoint>/app/pair`) to see what is asked and approve it, possibly narrower, or reject it. The command waits for the decision (at most ten minutes) and writes the token to the token file, atomically and owner-only (mode 0600), never over an existing file, and never prints it. The remote must have pairing enabled in its daemon.toml. `--remote` and `--token-file` default to `[hub.remote]` url and token_file in config.local.toml; point `[hub.remote] token_file` at the same file to use the token.",
        after_help = "Examples:\n  vulcan hub pair --remote https://vault.example/mcp --name sprite-a --profile agent --token-file ~/.config/vulcan/hub.token\n  vulcan hub pair --name sprite-a --profile agent --expires 30d --host sprite-7"
    )]
    Pair(HubPairArgs),
    #[command(
        about = "Serve the hub to Claude Code as a channel (stdio MCP server)",
        long_about = "Run as a Claude Code channel: a stdio MCP server that pushes what reaches you in the hub (posts in your threads, posts addressed to you, subscribed topics and paths) into the session as channel events, and posts replies with its `reply` tool. Register it as an MCP server and start Claude Code with `--dangerously-load-development-channels server:<name>`. It acts as `cli@<device>` (or `--session`) under `--permissions`, or, with `--remote`, as the connection a bearer token belongs to on a Vulcan MCP listener. It keeps its place in the feed in the user state directory, so posts sent while it was down arrive when it starts again; run concurrent agents under one grant with distinct `--session` labels, since the newest channel of an identity takes over delivery.",
        after_help = "Examples:\n  claude mcp add hub -- vulcan --root ~/notes hub channel --session gandalf\n  claude mcp add hub -- vulcan --root ~/notes hub channel --relay-permissions eric\n  vulcan hub channel --remote https://vault.example/mcp --token-env HUB_TOKEN"
    )]
    Channel {
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = 2,
            value_parser = clap::value_parser!(u64).range(1..=60),
            help = "How often to check for new posts"
        )]
        interval: u64,
        #[arg(
            long,
            value_name = "NAME",
            help = "Also send Claude Code's tool approval prompts to this person (declared in [hub.humans]) and relay their `yes <id>` or `no <id>`, answered in the web UI or Telegram"
        )]
        relay_permissions: Option<String>,
        #[arg(
            long,
            value_name = "N",
            default_value_t = 50,
            value_parser = clap::value_parser!(u64).range(0..=1000),
            help = "After a restart, push at most N of the items that arrived while no channel ran (older ones get one backlog notice and stay unread in the inbox); 0 keeps no cursor and starts at the hub's end every time"
        )]
        replay: u64,
    },
}

/// Where a hub command goes: this device's hub, or with `--remote` (or
/// `[hub.remote]` in `config.local.toml`) a hub on a Vulcan MCP listener.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum HubAskAction {
    #[command(about = "Show one ask")]
    Show {
        #[arg(help = "The ask's id")]
        ask: String,
    },
    #[command(about = "Withdraw your pending ask (or record that you did not act on its answer)")]
    Withdraw {
        #[arg(help = "The ask's id")]
        ask: String,
        #[arg(long, help = "Why")]
        reason: Option<String>,
    },
    #[command(about = "Forward an ask addressed to you to another address")]
    Forward {
        #[arg(help = "The ask's id")]
        ask: String,
        #[arg(help = "The new addressee")]
        to: String,
    },
    #[command(about = "Record what you did with the answer to your ask")]
    Outcome {
        #[arg(help = "The ask's id")]
        ask: String,
        #[arg(value_parser = ["applied", "not_applied", "failed"], help = "What became of it")]
        outcome: String,
        #[arg(long, help = "Why")]
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct HubPairArgs {
    #[arg(
        long,
        value_name = "URL",
        help = "The remote's MCP endpoint URL (HTTPS, or HTTP to loopback). Default: [hub.remote] url"
    )]
    pub remote: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "The connection's name in the hub: letters, digits or `._-@+`, never used on that hub before"
    )]
    pub name: String,
    #[arg(
        long,
        value_name = "PROFILE",
        help = "The permission profile to ask for: one the remote's pairing hands out"
    )]
    pub profile: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "The vault, on a remote that exposes several. Default: [hub.remote] vault"
    )]
    pub remote_vault: Option<String>,
    #[arg(
        long,
        value_name = "PRESET",
        help = "How long the token lasts: 1d, 7d, 30d, 90d or 1y, within the remote's max_expiry. Default: 90d, or the remote's maximum if shorter"
    )]
    pub expires: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Where to write the token (must not exist). Default: [hub.remote] token_file"
    )]
    pub token_file: Option<PathBuf>,
    #[arg(
        long,
        value_name = "LABEL",
        help = "What the Pair page shows this requester as, marked self-declared. Default: this host's name"
    )]
    pub host: Option<String>,
    #[arg(long, help = "Show the request without sending it")]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct HubRemoteArgs {
    #[arg(
        long,
        value_name = "URL",
        requires = "token_env",
        conflicts_with = "local",
        help = "Use the hub on a Vulcan MCP listener: its endpoint URL (HTTPS, or HTTP to loopback). The listener stamps the sender from the token. Default: [hub.remote] in config.local.toml"
    )]
    pub remote: Option<String>,
    #[arg(
        long,
        value_name = "VAR",
        requires = "remote",
        help = "Environment variable holding the bearer token for --remote"
    )]
    pub token_env: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        requires = "remote",
        help = "Vault on a named --remote"
    )]
    pub remote_vault: Option<String>,
    #[arg(long, help = "Use this device's hub even when [hub.remote] is set")]
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct HubActorArgs {
    #[arg(
        long,
        value_name = "NAME",
        help = "Act as this person, declared in `[hub.humans]`, instead of as `cli@<device>`"
    )]
    pub as_human: Option<String>,
    #[arg(
        long,
        conflicts_with = "as_human",
        value_name = "LABEL",
        help = "Act as this session of `cli@<device>`"
    )]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ScheduleCommand {
    #[command(about = "List the vault's jobs, where they run, and their next and last runs")]
    List,
    #[command(about = "Show one job with its definition, placement, and last outcomes")]
    Show {
        #[arg(help = "Job ID")]
        id: String,
    },
    #[command(about = "Show a job's next occurrences in UTC and its own time zone")]
    Next {
        #[arg(help = "Job ID")]
        id: String,
        #[arg(long, default_value_t = 5, help = "How many occurrences to show")]
        count: usize,
    },
    #[command(about = "Show a job's recorded runs, newest first")]
    History {
        #[arg(help = "Job ID")]
        id: String,
        #[arg(long, default_value_t = 20, help = "How many runs to show")]
        limit: usize,
    },
    #[command(about = "Run a job once, now, without the daemon")]
    Run {
        #[arg(help = "Job ID")]
        id: String,
        #[arg(long, help = "Authorize the job without running it")]
        dry_run: bool,
    },
    #[command(about = "Enable a job in the shared config")]
    Enable {
        #[arg(help = "Job ID")]
        id: String,
        #[arg(long, help = "Report the change without writing config.toml")]
        dry_run: bool,
    },
    #[command(about = "Disable a job in the shared config")]
    Disable {
        #[arg(help = "Job ID")]
        id: String,
        #[arg(long, help = "Report the change without writing config.toml")]
        dry_run: bool,
    },
    #[command(
        subcommand,
        about = "Require scheduled jobs to be signed by an allowed signer (trusted-commit)"
    )]
    Trust(ScheduleTrustCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ScheduleTrustCommand {
    #[command(about = "Show the trust policy, checkpoint, signed commits, and each job's state")]
    Status,
    #[command(
        about = "Switch the vault to trusted-commit and pin the newest signed commit as the checkpoint"
    )]
    Enable {
        #[arg(
            long,
            help = "OpenSSH allowed-signers file for execution signers, outside the vault"
        )]
        allowed_signers: std::path::PathBuf,
        #[arg(
            long = "principal",
            required = true,
            help = "Principal of that file that may authorize jobs (repeatable)"
        )]
        principals: Vec<String>,
        #[arg(long, help = "Ref whose tip is resolved [default: HEAD]")]
        source: Option<String>,
        #[arg(long, help = "Report what would change without writing anything")]
        dry_run: bool,
    },
    #[command(about = "Return the vault to repository trust and forget its checkpoint")]
    Disable {
        #[arg(long, help = "Report what would change without writing anything")]
        dry_run: bool,
    },
    #[command(
        about = "Pin a signed commit as the checkpoint, after a rollback, fork, or restored state"
    )]
    Accept {
        #[arg(help = "Signed commit to accept [default: the newest signed commit]")]
        commit: Option<String>,
        #[arg(long, help = "Show what would change for each job without accepting")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum VaultScanDirCommand {
    #[command(about = "List the remembered scan directories")]
    List,
    #[command(about = "Remember a directory to scan for vaults")]
    Add {
        #[arg(help = "Existing directory whose subdirectories may be vaults")]
        path: PathBuf,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
    #[command(about = "Forget a remembered scan directory")]
    Remove {
        #[arg(help = "Remembered scan directory")]
        path: PathBuf,
        #[arg(long, help = "Validate and report without writing registry state")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum VaultTokenCommand {
    #[command(about = "Create an API token for one registered vault and print it once")]
    Create {
        #[arg(help = "Registered vault ID")]
        id: String,
        #[arg(
            long,
            help = "Label to tell the token apart, such as the client that uses it"
        )]
        label: Option<String>,
        #[arg(
            long,
            help = "Create a feed token, which can only read the vault's task calendar feed (`GET /{id}/tasks.ics`) and may be put in a subscription URL"
        )]
        feed: bool,
        #[arg(
            long,
            conflicts_with = "feed",
            help = "Create a read-only token, which reaches only the vault's REST reads (`GET`), such as the companion's remote calendar views"
        )]
        read_only: bool,
        #[arg(
            long,
            conflicts_with_all = ["feed", "read_only"],
            requires_all = ["person", "label"],
            help = "Create a notify token, which can only send notifications to `POST <endpoint>/notify/<id>` on the MCP listener, as `--person`; the label is the source they are shown with"
        )]
        notify: bool,
        #[arg(
            long,
            conflicts_with_all = ["feed", "read_only", "notify", "per_hour"],
            requires_all = ["person", "device"],
            help = "Create a device token, which can only forward one device's sync notices and heartbeats to `POST <endpoint>/notify/<id>` on the MCP listener (`[notifications.forward]` in the device's daemon.toml)"
        )]
        forward: bool,
        #[arg(
            long,
            requires = "forward",
            value_name = "NAME",
            help = "The device a forward token is for: its identity in every record and in `vulcan notify devices`"
        )]
        device: Option<String>,
        #[arg(
            long,
            requires = "forward",
            help = "Revoke the device's current forward token in the same step, keeping its records and state"
        )]
        replace: bool,
        #[arg(
            long,
            help = "The `[notifications.people]` name a notify or forward token's notifications go to"
        )]
        person: Option<String>,
        #[arg(
            long,
            help = "Let a notify or forward token send `alert` notifications; without it they are capped at `notify`"
        )]
        may_alert: bool,
        #[arg(
            long,
            requires = "notify",
            value_name = "COUNT",
            help = "Notifications a notify token may send per hour (default 30)"
        )]
        per_hour: Option<u32>,
        #[arg(long, help = "Validate without creating or revealing a token")]
        dry_run: bool,
    },
    #[command(about = "List API tokens without their secrets")]
    List {
        #[arg(help = "Only tokens of this registered vault")]
        id: Option<String>,
    },
    #[command(about = "Revoke one API token by its ID, or every token of a scope")]
    Revoke {
        #[arg(
            required_unless_present = "scope",
            help = "Token ID from `vault token list`"
        )]
        token_id: Option<String>,
        #[arg(
            long,
            value_enum,
            conflicts_with = "token_id",
            help = "Revoke every token of this scope in every vault, such as `forward` before downgrading past the release that added it"
        )]
        scope: Option<ApiTokenScopeArg>,
        #[arg(long, help = "Report the tokens without revoking them")]
        dry_run: bool,
    },
}

/// An API token scope, for `vault token revoke --scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ApiTokenScopeArg {
    Vault,
    Read,
    Feed,
    Notify,
    Forward,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WebCommand {
    #[command(about = "Query the configured web search backend")]
    Search {
        #[arg(help = "Search query to send to the backend")]
        query: String,
        #[arg(
            long,
            value_enum,
            help = "Override the configured search backend (duckduckgo, kagi, exa, tavily, brave, auto)"
        )]
        backend: Option<SearchBackendArg>,
        #[arg(
            long,
            default_value_t = 10,
            help = "Maximum number of results to return"
        )]
        limit: usize,
    },
    #[command(about = "Fetch one URL as markdown, html, or raw content")]
    Fetch {
        #[arg(help = "URL to fetch")]
        url: String,
        #[arg(
            long,
            value_enum,
            default_value_t = WebFetchMode::Markdown,
            help = "Output mode for fetched content"
        )]
        mode: WebFetchMode,
        #[arg(long, help = "Write fetched output to this path")]
        save: Option<PathBuf>,
    },
    #[command(
        about = "Record web archive snapshots of the external URLs notes link to",
        after_help = WEB_ARCHIVE_AFTER_HELP
    )]
    Archive(Box<WebArchiveArgs>),
    #[command(about = "Inspect the web app's co-editing state on this device")]
    Collab {
        #[command(subcommand)]
        command: WebCollabCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct WebArchiveArgs {
    #[arg(
        help = "Native note query DSL selecting the notes; defaults to every note",
        conflicts_with = "query_json"
    )]
    pub query: Option<String>,
    #[arg(
        long = "query-json",
        help = "JSON note query payload; mutually exclusive with the positional query"
    )]
    pub query_json: Option<String>,
    #[arg(
        long = "note",
        value_name = "PATH",
        help = "Archive this note (repeatable); with a query, only named notes it selects"
    )]
    pub notes: Vec<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Archive profile from [web.archive.profiles]; defaults to [web.archive].default_profile"
    )]
    pub profile: Option<String>,
    #[arg(
        long = "url",
        value_name = "PREFIX",
        help = "Only URLs starting with PREFIX; repeatable"
    )]
    pub urls: Vec<String>,
    #[arg(long, value_enum, help = "Override the profile's recording policy")]
    pub record: Option<ArchiveRecordArg>,
    #[arg(
        long,
        value_enum,
        help = "Override the profile's mode: capture new snapshots or only look existing ones up"
    )]
    pub mode: Option<ArchiveModeArg>,
    #[arg(
        long,
        help = "Recapture URLs whose recorded snapshot is older than the profile's freshness_days and replace it"
    )]
    pub recapture: bool,
    #[arg(
        long,
        value_name = "N",
        help = "Distinct URLs to send to providers in this run (overrides max_urls)"
    )]
    pub max_urls: Option<usize>,
    #[arg(
        long,
        help = "Plan from the notes without contacting providers or writing files"
    )]
    pub dry_run: bool,
    #[arg(long, help = "Suppress auto-commit for this invocation")]
    pub no_commit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ArchiveRecordArg {
    Append,
    Replace,
    Frontmatter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ArchiveModeArg {
    Capture,
    Lookup,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WebCollabCommand {
    #[command(
        about = "List co-edited text kept because it could not reach its note, and restore or discard it",
        after_help = WEB_COLLAB_RECOVERIES_AFTER_HELP
    )]
    Recoveries {
        #[arg(
            long,
            value_name = "ID",
            conflicts_with = "discard",
            help = "Write the record's text as a note, at its path when no note is there, else beside it as `<name> (recovered <date>).md`, then delete the record"
        )]
        restore: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            help = "Delete the record without restoring it"
        )]
        discard: Option<String>,
        #[arg(long, help = "Report what would happen without writing or deleting")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WebFetchMode {
    Markdown,
    Html,
    Raw,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct RenderArgs {
    #[arg(help = "Markdown file to render; omit to read from stdin")]
    pub file: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        default_value_t = RenderMode::Terminal,
        help = "Rendering target for the Markdown input"
    )]
    pub mode: RenderMode,
    #[arg(
        long,
        help = "Render the terminal view from the source without evaluating dynamic content"
    )]
    pub raw: bool,
    #[arg(
        long = "dataviewjs",
        value_enum,
        help = "How evaluation treats dataviewjs blocks [default: on if the vault is trusted, else static]"
    )]
    pub dataview_js: Option<DataviewJsArg>,
}

/// How rendering treats `dataviewjs` blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum DataviewJsArg {
    /// Leave blocks unevaluated with a visible notice.
    #[default]
    Off,
    /// Evaluate in the strict sandbox with determinism constraints.
    Static,
    /// Evaluate with the configured sandbox tier and permission profile.
    On,
}

impl DataviewJsArg {
    /// The policy to render with: the flag when given, since the person at
    /// the terminal chose it for this command; else the vault's policy, which
    /// follows `vulcan trust` ([`vulcan_core::vault_dataview_js_policy`]).
    pub(crate) fn resolve(
        flag: Option<Self>,
        paths: &vulcan_core::VaultPaths,
    ) -> vulcan_core::DataviewJsRenderPolicy {
        flag.map_or_else(
            || vulcan_core::vault_dataview_js_policy(paths, None),
            Into::into,
        )
    }
}

impl From<DataviewJsArg> for vulcan_core::DataviewJsRenderPolicy {
    fn from(value: DataviewJsArg) -> Self {
        match value {
            DataviewJsArg::Off => Self::Off,
            DataviewJsArg::Static => Self::Static,
            DataviewJsArg::On => Self::On,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    Terminal,
    Html,
}

/// CLI-level search backend selector (mirrors `SearchBackendKind` from config).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SearchBackendArg {
    /// Disable `web search` and `web.search()` entirely.
    Disabled,
    /// Auto-detect: use the first backend whose API key env var is set.
    Auto,
    /// `DuckDuckGo` HTML search.
    Duckduckgo,
    /// Kagi Search.
    Kagi,
    /// Exa (formerly Metaphor) neural search.
    Exa,
    /// Tavily Search.
    Tavily,
    /// Brave Search.
    Brave,
    /// Ollama Web Search.
    Ollama,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DescribeFormatArg {
    JsonSchema,
    OpenaiTools,
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum McpTransportArg {
    #[default]
    Stdio,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum McpCommand {
    #[command(
        about = "List the device's logged MCP requests, newest first",
        long_about = "Every MCP request this device serves (stdio or HTTP, any vault) is logged with its caller, tool, arguments, outcome and latency in daily files under the Vulcan state directory, kept for 90 days. Arguments over 64 KiB are logged as their SHA-256 hash and size; results only as their size.",
        args_conflicts_with_subcommands = true
    )]
    Requests {
        #[command(subcommand)]
        command: Option<McpRequestsCommand>,
        #[command(flatten)]
        filters: McpRequestFilters,
        #[arg(long, default_value_t = 50, help = "Most requests to list")]
        limit: usize,
    },
    #[command(about = "Manage named remotely reachable MCP instances")]
    Remote {
        #[command(subcommand)]
        command: Box<McpRemoteCommand>,
    },
    #[command(about = "Inspect and revoke approved remote MCP connections")]
    Connections {
        #[command(subcommand)]
        command: McpConnectionsCommand,
    },
}

/// Which logged MCP requests `mcp requests` lists and `mcp requests stats`
/// counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct McpRequestFilters {
    #[arg(long, help = "Only requests from this connection grant (id or name)")]
    pub grant: Option<String>,
    #[arg(long, help = "Only calls of this tool")]
    pub tool: Option<String>,
    #[arg(
        long,
        help = "Only this outcome (`ok`, an error code, `jsonrpc:<code>`)"
    )]
    pub outcome: Option<String>,
    #[arg(
        long,
        value_name = "TIME",
        help = "Only requests at or after this RFC 3339 time or date"
    )]
    pub since: Option<String>,
    #[arg(
        long,
        value_name = "TIME",
        help = "Only requests before this RFC 3339 time or date (a date means its start)"
    )]
    pub until: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum McpRequestsCommand {
    #[command(about = "Show one logged MCP request")]
    Show {
        #[arg(help = "Request id")]
        id: String,
    },
    #[command(
        about = "Count logged MCP requests per tool and per grant",
        long_about = "Calls, errors by outcome code, truncated and paged results, and latency (median, 95th percentile and maximum, by nearest rank) of every logged MCP request matching the filters, overall, per tool (per method for requests that are not tool calls) and per connection grant (named by its newest name), most called first."
    )]
    Stats {
        #[command(flatten)]
        filters: McpRequestFilters,
    },
    #[command(about = "Show how forwarding the request log to a stream is going")]
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum McpRemoteCommand {
    #[command(about = "Initialize a device-global named MCP remote")]
    Init {
        #[arg(help = "Stable device-local name for this remote instance")]
        name: String,
        #[arg(long, help = "Public HTTPS MCP resource URL")]
        public_url: String,
        #[arg(long, help = "IndieAuth identity URL allowed to approve connections")]
        identity: String,
        #[arg(long, help = "Registered wiki ID; defaults to the current vault")]
        wiki: Option<String>,
        #[arg(
            long,
            help = "Listener address; defaults to the first available loopback port"
        )]
        bind: Option<String>,
        #[arg(long, default_value = "readonly", help = "Maximum permission profile")]
        ceiling_profile: String,
        #[arg(long, default_value = "readonly", help = "Recommended consent profile")]
        default_profile: String,
        #[arg(
            long,
            value_name = "HOST",
            help = "Only let OAuth clients redirect to HTTPS on this host or its subdomains (repeatable); by default any valid redirect is allowed and consent shows where it goes"
        )]
        redirect_host: Vec<String>,
        #[arg(
            long,
            help = "Validate and report without writing device configuration"
        )]
        dry_run: bool,
    },
    #[command(about = "List named MCP remotes")]
    List,
    #[command(about = "Show one named MCP remote")]
    Show {
        #[arg(help = "Named remote to inspect")]
        name: String,
    },
    #[command(about = "Update a stopped named MCP remote and its per-vault policy")]
    Set {
        #[arg(help = "Named remote to update")]
        name: String,
        #[arg(long, conflicts_with_all = ["add_wiki", "remove_wiki"], help = "Existing registered wiki whose profiles should change")]
        wiki: Option<String>,
        #[arg(
            long,
            conflicts_with = "remove_wiki",
            help = "Expose another registered wiki with its own profiles"
        )]
        add_wiki: Option<String>,
        #[arg(long, help = "Stop exposing a wiki and revoke its connection grants")]
        remove_wiki: Option<String>,
        #[arg(long, help = "Replacement listener address")]
        bind: Option<String>,
        #[arg(long, help = "Replacement exact public HTTPS MCP resource URL")]
        public_url: Option<String>,
        #[arg(long, help = "Replacement IndieAuth identity URL")]
        identity: Option<String>,
        #[arg(long, help = "Replacement maximum permission profile")]
        ceiling_profile: Option<String>,
        #[arg(long, help = "Replacement recommended consent profile")]
        default_profile: Option<String>,
        #[arg(
            long,
            value_name = "HOST",
            conflicts_with = "any_redirect",
            help = "Replace the OAuth redirect hosts clients are restricted to (repeatable)"
        )]
        redirect_host: Vec<String>,
        #[arg(
            long,
            help = "Drop the redirect host restriction so any valid redirect is allowed"
        )]
        any_redirect: bool,
        #[arg(long, help = "Validate and report without changing configuration")]
        dry_run: bool,
    },
    #[command(about = "Run one named MCP remote in the foreground")]
    Run {
        #[arg(help = "Named remote to run")]
        name: String,
    },
    #[command(about = "Migrate a stopped remote's credentials into device-local secret custody")]
    MigrateCredentials {
        #[arg(help = "Named remote whose legacy credentials should migrate")]
        name: String,
        #[arg(
            long,
            help = "Inspect migration sources and references without reading secrets or writing state"
        )]
        dry_run: bool,
    },
    #[command(about = "Remove a stopped named MCP remote and revoke its connections")]
    Remove {
        #[arg(help = "Named remote to remove")]
        name: String,
        #[arg(
            long,
            help = "Keep existing grants (they remain unusable without the instance)"
        )]
        preserve_grants: bool,
        #[arg(
            long,
            help = "Validate and report without changing configuration or grants"
        )]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum McpConnectionsCommand {
    #[command(about = "List approved MCP connections")]
    List {
        #[arg(long, help = "Limit results to one named remote")]
        remote: Option<String>,
    },
    #[command(about = "Show one approved MCP connection")]
    Show {
        #[arg(help = "Stable connection grant ID")]
        id: String,
    },
    #[command(about = "Revoke one approved MCP connection and its refresh-token families")]
    Revoke {
        #[arg(help = "Stable connection grant ID")]
        id: String,
        #[arg(long, help = "Validate and report without revoking the connection")]
        dry_run: bool,
    },
    #[command(
        about = "Create a static bearer token that acts as a named connection",
        long_about = "Create a service token for a program that cannot run OAuth, such as an agent's `[hub.remote]`. The token is a connection like an approved one: the agent hub calls it `grant:<name>`, its permission profile must stay within the remote's ceiling, and `connections list`, `show`, `rename` and `revoke` manage it. It is accepted as `Authorization: Bearer` on the remote's MCP endpoint, `/events` and `/hub/api`. It is printed once; only its hash is kept. It must expire, after at most a year; renew it with `--replace <old id>`, which binds the new token to the old one's principal in the agent hub and then revokes the old token, so the new one carries on as it (its threads, its pending asks, its read positions and thread read marks, its subscriptions and its webhook doorbells), as `rebind` does. `--replace` takes any connection of the same remote and wiki, an OAuth one or one revoked long ago included; a wiki without a hub on this device has nothing to bind.",
        after_help = "Examples:\n  vulcan mcp connections create-token sprites --remote citadel --profile agent --expires 365d\n  vulcan mcp connections create-token ci --expires 2027-06-30 --output json\n  vulcan mcp connections create-token --replace 01KXAMPLE0000000000000000 --expires 365d"
    )]
    CreateToken {
        #[arg(
            required_unless_present = "replace",
            help = "The connection's name in the agent hub: 1 to 64 letters, digits or `._-@+`; with --replace, defaults to the old connection's"
        )]
        name: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            help = "Replace this connection (renewing or rotating a token): revoke it, keep its name, wiki and profile unless given, and bind the new token to its hub principal"
        )]
        replace: Option<String>,
        #[arg(long, help = "Named remote; may be left out when the device has one")]
        remote: Option<String>,
        #[arg(
            long,
            help = "Exposed wiki; may be left out when the remote exposes one"
        )]
        wiki: Option<String>,
        #[arg(
            long,
            help = "Permission profile; defaults to the remote's default profile"
        )]
        profile: Option<String>,
        #[arg(
            long,
            help = "Lifetime: 1h, 1d, 7d, 30d, 90d or 365d, or a last day as YYYY-MM-DD within a year"
        )]
        expires: String,
        #[arg(long, help = "Validate and report without creating the token")]
        dry_run: bool,
    },
    #[command(
        about = "List signed-in web app sessions of named remotes",
        long_about = "List the browser sessions signed in to a named remote's web app. Sessions are kept hashed in the daemon's state, survive restarts, and end 30 days after their last use. The list never shows a session's token."
    )]
    Sessions {
        #[arg(long, help = "Limit results to one named remote")]
        remote: Option<String>,
    },
    #[command(about = "Sign one web app session out")]
    EndSession {
        #[arg(help = "Web session ID from `connections sessions`")]
        id: String,
        #[arg(long, help = "Validate and report without ending the session")]
        dry_run: bool,
    },
    #[command(
        about = "Name an approved MCP connection for the agent hub",
        long_about = "Set the name the vault's agent hub shows for this connection and addresses it by (`grant:<name>`). Names are unique among a vault's active connections. Without a name, the connection is shown as `grant-<id prefix>`."
    )]
    Rename {
        #[arg(help = "Stable connection grant ID")]
        id: String,
        #[arg(help = "New name: 1 to 64 letters, digits or `._-@+`")]
        name: Option<String>,
        #[arg(long, conflicts_with = "name", help = "Remove the connection's name")]
        clear: bool,
        #[arg(long, help = "Validate and report without renaming the connection")]
        dry_run: bool,
    },
    #[command(
        about = "Let a connection act as an earlier one in the agent hub",
        long_about = "Bind a connection to the principal of an earlier connection of the same wiki, so it answers that connection's asks and reads its direct threads (a client that registered again, a device renamed). Its read positions and thread read marks, subscriptions and webhook doorbells move to the new connection, and its pending asks stay pending. The earlier connection must be revoked, or revoked by this command with --revoke-old, which binds first so the read positions survive; an earlier connection the hub already knows as revoked has none left, and the new one starts as having read everything so far. Positions merge by the higher one, so a connection with its own history keeps the further of the two. Recorded in the vault's hub as `principal.bound`; `unbind` reverses it."
    )]
    Rebind {
        #[arg(help = "Stable ID of the connection that takes over")]
        id: String,
        #[arg(long, help = "Stable ID of the earlier connection (or `grant:<id>`)")]
        to: String,
        #[arg(long, help = "Revoke the earlier connection in the same step")]
        revoke_old: bool,
        #[arg(long, help = "Validate and report without changing anything")]
        dry_run: bool,
    },
    #[command(
        about = "Re-approve connections whose permission profile grew past their approval",
        long_about = "A connection's consent approved its permission profile as it was then. When the profile later allows more (an edit to the vault's config), the connection is refused (\"current permission policy is not a safe attenuation of the approved grant\") until it is approved again, so a widened profile never reaches existing connections silently. This command is that approval, made by the device's operator: it lists, for each connection, what its profile now allows beyond its approval, and on confirmation approves exactly what it listed, so the connection works again without a new token; a profile changed in between is refused (\"the profile changed since the preview; run again\"). Review the changes first: whoever could edit the vault's config, an agent included, could have widened the profile. It never passes the remote's ceiling and never revives a revoked or expired connection. `--all` takes every voided service token; an OAuth connection (an app approved on the consent page) is re-approved only by its ID. `--all` exits non-zero when it skipped any connection, and an error partway names the connections already re-approved. In a terminal it asks before approving; elsewhere review with --dry-run, then pass --yes.",
        after_help = "Examples:\n  vulcan mcp connections reapprove --all --dry-run\n  vulcan mcp connections reapprove --all --yes\n  vulcan mcp connections reapprove 01KXAMPLE0000000000000000 --yes --output json"
    )]
    Reapprove {
        #[arg(
            required_unless_present = "all",
            conflicts_with = "all",
            help = "Stable connection grant ID (or `grant:<id>`)"
        )]
        id: Option<String>,
        #[arg(
            long,
            help = "Every voided service token; OAuth connections only by ID"
        )]
        all: bool,
        #[arg(long, requires = "all", help = "With --all, one named remote only")]
        remote: Option<String>,
        #[arg(
            long,
            help = "Approve without asking; required when not run in a terminal"
        )]
        yes: bool,
        #[arg(long, help = "Show what would be approved without approving it")]
        dry_run: bool,
    },
    #[command(about = "Make a rebound connection its own principal in the agent hub again")]
    Unbind {
        #[arg(help = "Stable connection grant ID")]
        id: String,
        #[arg(long, help = "Validate and report without changing anything")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum QueryEngineArg {
    /// Auto-detect: DQL when input starts with TABLE/LIST/TASK/CALENDAR, native DSL otherwise
    Auto,
    /// Vulcan native query DSL (`from notes where …`)
    #[value(name = "vulcan", alias = "dsl")]
    Dsl,
    /// Dataview Query Language (`TABLE … FROM … WHERE …`)
    Dql,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum QueryFormatArg {
    Table,
    Paths,
    Detail,
    Count,
    /// Tab-separated values (one row per note, easy for shell pipelines)
    Tsv,
    /// Comma-separated values (RFC 4180)
    Csv,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PeriodicSubcommand {
    #[command(about = "List indexed periodic notes")]
    List {
        #[arg(long = "type", help = "Restrict results to one period type")]
        period_type: Option<String>,
    },
    #[command(about = "Show missing periodic notes in a date range")]
    Gaps {
        #[arg(long = "type", help = "Restrict gaps to one period type")]
        period_type: Option<String>,
        #[arg(long, help = "Start date for the gap window")]
        from: Option<String>,
        #[arg(long, help = "End date for the gap window")]
        to: Option<String>,
    },
    #[command(about = "Display a periodic note for a given date")]
    Show {
        #[arg(long = "type", help = "Period type: daily, weekly, or monthly")]
        period_type: String,
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "Target date (YYYY-MM-DD, yesterday, -1, ...); defaults to today"
        )]
        date: Option<String>,
    },
    #[command(about = "Append text to a periodic note")]
    Append {
        #[arg(
            allow_hyphen_values = true,
            help = "Text to append; may start with `-`, as list items do"
        )]
        text: String,
        #[arg(long = "type", help = "Period type: daily, weekly, or monthly")]
        period_type: String,
        #[arg(long, help = "Heading to append under (created if missing)")]
        heading: Option<String>,
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "Target date (YYYY-MM-DD, yesterday, -1, ...); defaults to today"
        )]
        date: Option<String>,
        #[arg(
            long,
            help = "Report the resulting note without writing it or creating a missing one"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Open or create the weekly note for a date")]
    Weekly {
        #[command(flatten)]
        args: PeriodicOpenArgs,
    },
    #[command(about = "Open or create the monthly note for a date")]
    Monthly {
        #[command(flatten)]
        args: PeriodicOpenArgs,
    },
    #[command(about = "Export events from periodic notes as an iCal feed")]
    ExportIcs {
        #[arg(long = "type", help = "Period type: daily, weekly, or monthly")]
        period_type: String,
        #[arg(long, help = "Start date for the export range")]
        from: Option<String>,
        #[arg(long, help = "End date for the export range")]
        to: Option<String>,
        #[arg(long, help = "Write the .ics output to this file path")]
        path: Option<PathBuf>,
        #[arg(long, help = "Override the calendar display name")]
        calendar_name: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DataviewCommand {
    #[command(
        about = "Evaluate Dataview inline expressions from one note",
        long_about = "Evaluate one note's inline DQL expressions (`= …`) and, when the vault enables them, its inline DataviewJS expressions (`$= …`). A note's DataviewJS shares one scope run top to bottom, so `$= test = 3` makes `test` available to later expressions and blocks; JSON output lists those values under `js_results`."
    )]
    Inline {
        #[arg(help = "Note path, filename, or alias containing inline expressions")]
        file: String,
    },
    #[command(about = "Evaluate a Dataview DQL query string")]
    Query {
        #[arg(help = "Quoted DQL query string")]
        dql: String,
    },
    #[command(about = "Evaluate a DataviewJS snippet directly")]
    QueryJs {
        #[arg(help = "Quoted DataviewJS snippet")]
        js: String,
        #[arg(
            long,
            help = "Optional current note path, filename, or alias for dv.current()/this"
        )]
        file: Option<String>,
    },
    #[command(about = "Evaluate indexed Dataview code blocks from one note")]
    Eval {
        #[arg(help = "Note path, filename, or alias containing Dataview blocks")]
        file: String,
        #[arg(long, help = "0-based Dataview block index to evaluate")]
        block: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TasksCommand {
    #[command(about = "Create one TaskNotes task file")]
    Add {
        #[arg(help = "Task title or natural-language task input")]
        text: String,
        #[arg(
            long,
            help = "Skip natural-language parsing and use the raw text as the title"
        )]
        no_nlp: bool,
        #[arg(long, help = "Explicit task status")]
        status: Option<String>,
        #[arg(long, help = "Explicit task priority")]
        priority: Option<String>,
        #[arg(long, help = "Explicit due date or natural-language date phrase")]
        due: Option<String>,
        #[arg(long, help = "Explicit scheduled date or natural-language date phrase")]
        scheduled: Option<String>,
        #[arg(long = "context", help = "Context to add; repeat for multiple values")]
        contexts: Vec<String>,
        #[arg(
            long = "project",
            help = "Project note link or name; repeat for multiple values"
        )]
        projects: Vec<String>,
        #[arg(long = "tag", help = "Tag to add; repeat for multiple values")]
        tags: Vec<String>,
        #[arg(long, help = "Optional note template name")]
        template: Option<String>,
        #[arg(
            long = "reminder",
            allow_hyphen_values = true,
            value_name = "SPEC",
            help = "Reminder to add: an offset such as -15m, due-1h, or scheduled+0m (relative to due, else scheduled), or a date-time such as 2026-11-05T14:00; repeat for several"
        )]
        reminders: Vec<String>,
        #[arg(
            long = "blocked-by",
            value_name = "TASK",
            help = "Task this one waits for, as a wikilink such as [[phoenix-check]]; repeat for several"
        )]
        blocked_by: Vec<String>,
        #[arg(
            long = "field",
            value_name = "KEY=VALUE",
            help = "Further frontmatter field, custom ones included, with a YAML value (owner=agent, needs=[shell]); repeat for several"
        )]
        fields: Vec<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "File name for the new task note in the tasks folder, such as phoenix-check (.md is added), instead of one made from the title; no folders or `..`, and an existing file is refused"
        )]
        filename: Option<String>,
        #[arg(
            long,
            value_name = "TEXT",
            allow_hyphen_values = true,
            help = "Markdown written below the frontmatter in the same change; `-` reads it from standard input"
        )]
        body: Option<String>,
        #[arg(long, help = "Report the planned task file without writing it")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Display one TaskNotes task with its structured properties")]
    Show {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
    },
    #[command(about = "Open one TaskNotes task file in $EDITOR")]
    Edit {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Update one TaskNotes task property")]
    Set {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(
            required = true,
            num_args = 2..,
            value_names = ["PROPERTY", "VALUE"],
            help = "PROPERTY VALUE pairs, written in one change: a logical TaskNotes field name (status, due, blockedBy, ...) or any frontmatter property, then its new YAML value (`null` removes it, `[a, b]` is a list, a lone [[wikilink]] stays a string)"
        )]
        fields: Vec<String>,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Mark one task as completed")]
    Complete {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(
            long,
            help = "Recurring instance date to complete (YYYY-MM-DD); defaults to the scheduled/due date or today"
        )]
        date: Option<String>,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Archive one completed TaskNotes task")]
    Archive {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Convert an existing note into a TaskNotes task")]
    Convert {
        #[arg(help = "Note path, filename, or alias to convert")]
        file: String,
        #[arg(
            long,
            help = "1-based source line to convert instead of converting the whole note"
        )]
        line: Option<i64>,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Append one inline task to a note")]
    Create {
        #[arg(help = "Task title or natural-language task input")]
        text: String,
        #[arg(
            long = "in",
            help = "Target note path, filename, or alias; defaults to the configured inbox note"
        )]
        note: Option<String>,
        #[arg(long, help = "Explicit due date or natural-language date phrase")]
        due: Option<String>,
        #[arg(long, help = "Explicit priority name")]
        priority: Option<String>,
        #[arg(long, help = "Report the planned change without writing the note")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Change one task's due date")]
    Reschedule {
        #[arg(help = "Task path, filename, alias, title, or <note>:<line> for inline tasks")]
        task: String,
        #[arg(long, help = "New due date or natural-language date phrase")]
        due: String,
        #[arg(long, help = "Report the planned change without writing the task")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Append a dated line to a task note's ## Log section")]
    Log {
        #[arg(help = "Task slug: its id property, else its file name")]
        task: String,
        #[arg(help = "What to log")]
        text: String,
        #[arg(
            long,
            help = "Also post the line to the hub thread about the task that you started or posted in (one whose reference a reader of the note set)"
        )]
        post: bool,
        #[arg(
            long,
            requires = "post",
            help = "With --post: the thread to post to, needed unless exactly one such thread is yours"
        )]
        thread: Option<String>,
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
        #[arg(long, help = "Report the planned change without writing the task")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "List the hub threads that reference a task and open the newest")]
    Thread {
        #[arg(help = "Task slug: its id property, else its file name")]
        task: String,
        #[arg(long, help = "List the threads without opening the newest")]
        list: bool,
        #[command(flatten)]
        actor: HubActorArgs,
        #[command(flatten)]
        target: HubRemoteArgs,
    },
    #[command(about = "Evaluate a Tasks plugin query string")]
    Query {
        #[arg(help = "Quoted Tasks query string")]
        query: String,
    },
    #[command(about = "Evaluate indexed Tasks code blocks from one note")]
    Eval {
        #[arg(help = "Note path, filename, or alias containing Tasks blocks")]
        file: String,
        #[arg(long, help = "0-based Tasks block index to evaluate")]
        block: Option<usize>,
    },
    #[command(about = "List indexed tasks with an optional filter")]
    List {
        #[arg(long, help = "Optional Tasks DSL query or Dataview expression filter")]
        filter: Option<String>,
        #[arg(
            long,
            value_enum,
            help = "Restrict results to TaskNotes file tasks, inline tasks, or both; defaults to [tasks] default_source"
        )]
        source: Option<TasksListSourceArg>,
        #[arg(
            long,
            help = "Match a status symbol, name, type, or TaskNotes status string"
        )]
        status: Option<String>,
        #[arg(long, help = "Match one priority name")]
        priority: Option<String>,
        #[arg(long = "due-before", help = "Require due dates before this value")]
        due_before: Option<String>,
        #[arg(long = "due-after", help = "Require due dates after this value")]
        due_after: Option<String>,
        #[arg(long, help = "Require one matching TaskNotes project link")]
        project: Option<String>,
        #[arg(long, help = "Require one matching TaskNotes context value")]
        context: Option<String>,
        #[arg(long = "group-by", help = "Group the output by one task field")]
        group_by: Option<String>,
        #[arg(long = "sort-by", help = "Sort the output by one task field")]
        sort_by: Option<String>,
        #[arg(long, help = "Include archived TaskNotes in the result set")]
        include_archived: bool,
    },
    #[command(about = "Show upcoming recurring task instances")]
    Next {
        #[arg(help = "Maximum number of upcoming task instances to return")]
        count: usize,
        #[arg(
            long,
            help = "Reference date for recurrence expansion (defaults to today)"
        )]
        from: Option<String>,
    },
    #[command(about = "List currently blocked tasks with their blocking dependencies")]
    Blocked,
    #[command(about = "Show the task dependency graph")]
    Graph,
    #[command(about = "Manage TaskNotes time tracking sessions")]
    Track {
        #[command(subcommand)]
        command: TasksTrackCommand,
    },
    #[command(about = "Add or remove reminders on one TaskNotes task")]
    Reminder {
        #[command(subcommand)]
        command: TasksReminderCommand,
    },
    #[command(about = "Manage TaskNotes pomodoro sessions")]
    Pomodoro {
        #[command(subcommand)]
        command: TasksPomodoroCommand,
    },
    #[command(
        about = "List reminders due within a time window",
        long_about = "List reminders due within a time window: TaskNotes `reminders`, and reminders on inline tasks (`⏰ 2026-11-07 10:00`, `(@2026-11-07 10:00)`, or `[remind:: 2026-11-07T10:00]`). Inline reminder times are wall-clock times in `tasks.reminders.timezone` (the device timezone when unset); a reminder without a time uses `tasks.reminders.default_time`. With `tasks.reminders.due_dates = \"notify\"`, an inline due date alone also fires at the default time. TaskNotes dates without a zone are read in the same timezone, and a relative TaskNotes reminder on a bare date is anchored at the default time. Each row carries a stable `occurrence_id` for de-duplicating deliveries."
    )]
    Reminders {
        #[arg(
            long,
            default_value = "1d",
            help = "Show reminders up to this duration ahead; overdue reminders are included"
        )]
        upcoming: String,
    },
    #[command(
        about = "Export open TaskNotes tasks as an ICS calendar, reminders as alarms",
        long_about = "Export open TaskNotes tasks in a date window as an iCalendar feed. Each task becomes an event on its scheduled day (else its due day): timed when that date has a time, lasting its time estimate (30 minutes without one), otherwise all-day. A recurring task contributes one event per open occurrence in the window; completed and skipped instances are left out. Each TaskNotes reminder becomes an alarm firing at the instant `tasks reminders` reports, so a calendar app that subscribes to or imports the file delivers the reminders. Event UIDs are stable, so re-importing updates events instead of duplicating them. Inline tasks are not exported."
    )]
    ExportIcs {
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "First day of the window (YYYY-MM-DD, today, -1w, ...); defaults to today"
        )]
        from: Option<String>,
        #[arg(
            long,
            allow_hyphen_values = true,
            help = "Last day of the window; defaults to 60 days after --from"
        )]
        to: Option<String>,
        #[arg(long, help = "Write the calendar to this .ics file instead of stdout")]
        path: Option<PathBuf>,
        #[arg(long, help = "Calendar name to embed in the export")]
        calendar_name: Option<String>,
    },
    #[command(about = "List TaskNotes tasks due within a time window")]
    Due {
        #[arg(
            long,
            default_value = "7d",
            help = "Show due tasks up to this duration ahead; overdue tasks are included"
        )]
        within: String,
    },
    #[command(about = "Inspect TaskNotes Bases views")]
    View {
        #[command(subcommand)]
        command: TasksViewCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TasksReminderCommand {
    #[command(about = "Add one reminder to a TaskNotes task")]
    Add {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(
            allow_hyphen_values = true,
            value_name = "SPEC",
            help = "An offset such as -15m, due-1h, or scheduled+0m (relative to due, else scheduled), or a date-time such as 2026-11-05T14:00"
        )]
        spec: String,
        #[arg(long, help = "Optional reminder text")]
        description: Option<String>,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Remove one reminder from a TaskNotes task by its id")]
    Remove {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(help = "Reminder id, as `tasks show` or `tasks reminders` reports it")]
        id: String,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TasksTrackCommand {
    #[command(about = "Start time tracking for one TaskNotes task")]
    Start {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(long, help = "Optional description for the started session")]
        description: Option<String>,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Stop the active time tracking session")]
    Stop {
        #[arg(help = "Optional task path, filename, alias, or title")]
        task: Option<String>,
        #[arg(long, help = "Report the planned change without writing the task file")]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Show the currently active time tracking session")]
    Status,
    #[command(about = "Show time entries for one TaskNotes task")]
    Log {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
    },
    #[command(about = "Summarize tracked time across TaskNotes tasks")]
    Summary {
        #[arg(
            long,
            value_enum,
            default_value_t = TasksTrackSummaryPeriodArg::Week,
            help = "Summary window"
        )]
        period: TasksTrackSummaryPeriodArg,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TasksPomodoroCommand {
    #[command(about = "Start a pomodoro work session for one TaskNotes task")]
    Start {
        #[arg(help = "Task path, filename, alias, or title")]
        task: String,
        #[arg(
            long,
            help = "Report the planned change without writing session history"
        )]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Stop the active pomodoro session")]
    Stop {
        #[arg(help = "Optional task path, filename, alias, or title")]
        task: Option<String>,
        #[arg(
            long,
            help = "Report the planned change without writing session history"
        )]
        dry_run: bool,
        #[arg(long, help = "Skip auto-commit even when enabled in config")]
        no_commit: bool,
    },
    #[command(about = "Show the currently active pomodoro session")]
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TasksViewCommand {
    #[command(about = "Evaluate one TaskNotes Bases view or .base file")]
    Show {
        #[arg(help = "View name, file stem, or vault-relative .base path")]
        name: String,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "List available TaskNotes Bases views")]
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TasksTrackSummaryPeriodArg {
    Day,
    Week,
    Month,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TasksListSourceArg {
    #[value(name = "tasknotes", alias = "file")]
    Tasknotes,
    Inline,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum RelationshipFormatArg {
    /// Vulcan's layout: a new property with one link is a single value.
    #[default]
    Native,
    /// Always a list of `"[[Target]]"`, as the Wikilink Types plugin writes it.
    WikilinkTypes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RelationshipDirectionArg {
    /// Add annotated targets to the frontmatter properties.
    AliasToFrontmatter,
    /// Annotate existing body links to the targets the properties list.
    FrontmatterToAlias,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum RefactorRelationshipsCommand {
    #[command(
        about = "Compare `@type` alias annotations with frontmatter relationship properties and add what one side lacks",
        after_help = "Notes:\n  Without --direction, the disagreements are reported and nothing is written.\n  A direction only adds: entries or annotations the other side lacks are reported, never\n  removed, and no other YAML key or body text changes. frontmatter-to-alias annotates an\n  existing wikilink to the target; it never adds links. --format wikilink-types writes\n  frontmatter as Obsidian's Wikilink Types plugin does (always lists).\n\nExamples:\n  vulcan refactor relationships reconcile\n  vulcan refactor relationships reconcile --direction alias-to-frontmatter --dry-run\n  vulcan refactor relationships reconcile 'from notes where file.folder = \"Decisions\"' --direction frontmatter-to-alias --format wikilink-types"
    )]
    Reconcile {
        #[arg(
            help = "Native note query DSL selecting the notes to reconcile; defaults to every note",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query"
        )]
        query_json: Option<String>,
        #[arg(
            long,
            value_enum,
            help = "Which side to complete; without it, only report disagreements"
        )]
        direction: Option<RelationshipDirectionArg>,
        #[arg(
            long,
            value_enum,
            default_value_t,
            help = "Layout of written frontmatter properties"
        )]
        format: RelationshipFormatArg,
        #[arg(long, help = "Report planned changes without writing them")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum NavigationFormatArg {
    /// Waypoint and Landmark markers, the only persisted format.
    #[default]
    Waypoint,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum NavigationCommand {
    #[command(about = "Report the state of generated navigation regions without writing")]
    Plan {
        #[arg(
            help = "Native note query DSL selecting the notes to plan; defaults to every note",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query"
        )]
        query_json: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t,
            help = "Persisted format of the generated regions"
        )]
        format: NavigationFormatArg,
    },
    #[command(about = "Regenerate stale generated navigation regions and expand triggers")]
    Reconcile {
        #[arg(
            help = "Native note query DSL selecting the notes to reconcile; defaults to every note",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query"
        )]
        query_json: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t,
            help = "Persisted format of the generated regions"
        )]
        format: NavigationFormatArg,
        #[arg(long, help = "Report the notes that would change without writing them")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum NotifyChannelArg {
    /// SMTP mail through `[notifications.email]`.
    #[default]
    Email,
    /// Companion-app push through `[notifications.home_assistant]`.
    #[value(name = "home_assistant", alias = "home-assistant")]
    HomeAssistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum NotifyCommand {
    #[command(about = "Send a sample notification to a person now, through one channel")]
    Test {
        #[arg(long, help = "The person, a name in `[notifications.people]`")]
        person: String,
        #[arg(
            long,
            value_enum,
            default_value_t,
            help = "The channel to send through"
        )]
        channel: NotifyChannelArg,
        #[arg(
            long,
            default_value = "sync",
            help = "The kind the sample is labelled with (ask, message, watch, reminder, digest, validation, sync, route, external)"
        )]
        kind: String,
        #[arg(
            long,
            help = "Show the mail or Home Assistant call that would be sent without sending it"
        )]
        dry_run: bool,
    },
    #[command(about = "Show this device's role, its channels, mutes and the notification outbox")]
    Status {
        #[arg(
            long,
            help = "Also log in to the SMTP server and check the Home Assistant token and notify services, without sending"
        )]
        probe: bool,
    },
    #[command(
        about = "Show every checkout's sync health: this device's and the devices that forward their sync notices here"
    )]
    Devices {
        #[command(subcommand)]
        command: Option<NotifyDevicesCommand>,
    },
    #[command(
        about = "Check `[notifications.forward]`: where this device forwards its sync notices and heartbeats"
    )]
    Forward {
        #[command(subcommand)]
        command: NotifyForwardCommand,
    },
    #[command(
        about = "End hub mutes set from notification buttons (Mute thread, Mute sender) in this vault"
    )]
    Unmute {
        #[arg(long, help = "The person, a name in `[notifications.people]`")]
        person: String,
        #[arg(long, help = "End the mute of this thread ID", conflicts_with_all = ["sender", "all"])]
        thread: Option<String>,
        #[arg(
            long,
            help = "End the mute of this sender (`human:<name>` or an agent's grant name)",
            conflicts_with = "all"
        )]
        sender: Option<String>,
        #[arg(long, help = "End every mute of the person in this vault")]
        all: bool,
        #[arg(long, help = "Report the mutes that would end without ending them")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum NotifyForwardCommand {
    #[command(
        about = "Send a heartbeat and a test notice to the collector, which records the notice as silent"
    )]
    Test {
        #[arg(long, help = "Show the heartbeat and the URL without sending anything")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum NotifyDevicesCommand {
    #[command(
        about = "Forget a forwarding device's state here, such as after revoking its token for good"
    )]
    Forget {
        #[arg(help = "The device name, as `vulcan notify devices` shows it")]
        device: String,
        #[arg(
            long,
            help = "Report whether the device is known without forgetting it"
        )]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LintCommand {
    #[command(
        about = "Check the prose of notes with the configured language checker (LanguageTool)"
    )]
    Language {
        #[arg(
            help = "Native note query DSL selecting the notes to check; defaults to every note",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query"
        )]
        query_json: Option<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Apply this [language_check.profiles] entry"
        )]
        profile: Option<String>,
        #[arg(
            long,
            value_name = "CODE",
            help = "Language code for every note, such as en-US, or auto; overrides note properties"
        )]
        language: Option<String>,
        #[arg(long, conflicts_with = "no_picky", help = "Use the picky level")]
        picky: bool,
        #[arg(
            long,
            help = "Use the default level even where config or a note asks for picky"
        )]
        no_picky: bool,
        #[arg(
            long = "disable-rule",
            value_name = "RULE",
            help = "Leave out this rule id too; repeatable"
        )]
        disable_rules: Vec<String>,
        #[arg(
            long = "disable-category",
            value_name = "CATEGORY",
            help = "Leave out this category id too; repeatable"
        )]
        disable_categories: Vec<String>,
        #[arg(long, help = "Exit with status 2 when any issue is found")]
        exit_code: bool,
    },
    #[command(about = "Apply accepted suggestions from a saved `lint language` JSON report")]
    Apply {
        #[arg(
            help = "The report: a file written by `vulcan --output json lint language`, or - for stdin"
        )]
        report: std::path::PathBuf,
        #[arg(
            long,
            value_name = "ID[=N]",
            help = "Accept this diagnostic with its first replacement, or its Nth; repeatable"
        )]
        accept: Vec<String>,
        #[arg(long, help = "Accept every fixable diagnostic's first replacement")]
        all: bool,
        #[arg(long, help = "Preview the patches without writing")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum AssetsCommand {
    #[command(
        about = "Download remote images and decode data images into vault attachments, then rewrite their references",
        long_about = "Asset localization: download remote images and decode `data:` images into vault \
attachments, then rewrite the references whose file was written and verified. See `vulcan help assets` \
for discovery, naming, and network limits. Migrating from Obsidian's Local Images Plus plugin: the \
attachments and embeds it leaves are ordinary vault files, and `vulcan config import local-images-plus` \
copies the settings that map onto `[assets.localize]`."
    )]
    Localize {
        #[arg(
            help = "Native note query DSL selecting the notes to localize; defaults to every note",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query"
        )]
        query_json: Option<String>,
        #[arg(
            long,
            value_name = "PROFILE",
            help = "Send the headers or cookies (from the environment or a browser) of this [assets.localize.credentials] profile (config.local.toml) to its domains"
        )]
        credentials: Option<String>,
        #[arg(
            long,
            help = "Plan without downloading or writing: data images are decoded, remote images are listed"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "List attachments with identical bytes and the copy each group would keep")]
    Duplicates,
    #[command(
        about = "Point references to duplicate attachments at one copy, then move the others to .trash/"
    )]
    Dedupe {
        #[arg(
            long,
            help = "Report the rewrites and removals without changing anything"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Re-encode image attachments as PNG, JPEG, or WebP and point their links at the copies (opt-in)",
        long_about = "Opt-in image conversion, separate from localization, which stores bytes as \
downloaded. Each selected image attachment (PNG, JPEG, GIF, WebP, BMP) is re-encoded with pure-Rust \
codecs, written next to the original with the new extension through a verified staging file, and its \
links and embeds are pointed at the copy. Originals stay unless --trash-originals moves them to .trash/ \
once nothing links them. Losses are reported per image: alpha_dropped, lossy_reencode, animation_lost, \
metadata_stripped, bit_depth_reduced, and larger_output. PNG and WebP output is lossless; --quality \
sets JPEG quality (default 85). The ICC profile and EXIF data are carried over."
    )]
    Convert {
        #[arg(help = "Image attachments or folders to convert; every image attachment by default")]
        paths: Vec<String>,
        #[arg(
            long,
            value_name = "FORMAT",
            value_parser = ["png", "jpeg", "jpg", "webp"],
            help = "The format to write"
        )]
        to: String,
        #[arg(
            long,
            value_name = "FORMATS",
            value_delimiter = ',',
            help = "Only convert sources in these formats (bmp, gif, jpeg, png, webp), comma-separated"
        )]
        from: Vec<String>,
        #[arg(
            long,
            value_parser = clap::value_parser!(u8).range(1..=100),
            help = "JPEG quality, 1 to 100 (default 85); PNG and WebP output is lossless"
        )]
        quality: Option<u8>,
        #[arg(
            long,
            help = "Move each original to .trash/ once its links point at the converted copy"
        )]
        trash_originals: bool,
        #[arg(
            long,
            help = "Report the conversions, their losses, and the notes they would change without writing"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "List attachments nothing links or embeds; --trash moves them to .trash/")]
    Orphans {
        #[arg(long, help = "Move the orphans to the vault's .trash/ folder")]
        trash: bool,
        #[arg(
            long,
            requires = "trash",
            help = "Report what --trash would move without moving it"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CanvasCommand {
    #[command(
        about = "List indexed canvases and Excalidraw drawings with node, edge, or element counts"
    )]
    List,
    #[command(
        about = "Summarize one canvas (nodes by type, edges, file references, groups) or drawing (elements by type, file references, text)"
    )]
    Show {
        #[arg(help = "Canvas or drawing: path, path without its extension, or unique name")]
        path: String,
    },
    #[command(
        about = "List one canvas's nodes or one drawing's elements with type, position, and a preview"
    )]
    Nodes {
        #[arg(help = "Canvas or drawing: path, path without its extension, or unique name")]
        path: String,
    },
    #[command(about = "List one canvas's edges with the nodes they join and their labels")]
    Edges {
        #[arg(help = "Canvas or drawing: path, path without its extension, or unique name")]
        path: String,
    },
    #[command(
        about = "Check a canvas or drawing file as written: structure, overlapping nodes, missing files"
    )]
    Validate {
        #[arg(help = "Canvas or drawing: path, path without its extension, or unique name")]
        path: String,
    },
    #[command(about = "List the vault files one canvas or drawing names and whether they exist")]
    Refs {
        #[arg(help = "Canvas or drawing: path, path without its extension, or unique name")]
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum KanbanCommand {
    #[command(about = "List indexed Kanban boards")]
    List,
    #[command(about = "Display one Kanban board by column")]
    Show {
        #[arg(help = "Board path, filename, or alias")]
        board: String,
        #[arg(long, help = "Include card details in the output")]
        cards: bool,
        #[arg(long, help = "Include archived cards in the output")]
        include_archive: bool,
    },
    #[command(about = "List cards from one Kanban board")]
    Cards {
        #[arg(help = "Board path, filename, or alias")]
        board: String,
        #[arg(long, help = "Restrict cards to one column title")]
        column: Option<String>,
        #[arg(
            long,
            help = "Restrict cards to one task status character, name, or type"
        )]
        status: Option<String>,
    },
    #[command(about = "Move one Kanban card into the archive column")]
    Archive {
        #[arg(help = "Board path, filename, or alias")]
        board: String,
        #[arg(help = "Card id, block id, line number, or exact card text")]
        card: String,
        #[arg(long, help = "Preview the archive operation without writing the board")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Move one Kanban card between active columns")]
    Move {
        #[arg(help = "Board path, filename, or alias")]
        board: String,
        #[arg(help = "Card id, block id, line number, or exact card text")]
        card: String,
        #[arg(help = "Destination column title")]
        target_column: String,
        #[arg(long, help = "Preview the move without writing the board")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Add one Kanban card to an active column")]
    Add {
        #[arg(help = "Board path, filename, or alias")]
        board: String,
        #[arg(help = "Destination column title")]
        column: String,
        #[arg(help = "Card title text to add")]
        text: String,
        #[arg(long, help = "Preview the add without writing the board")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum RefactorCommand {
    #[command(about = "Rename an alias inside one note's frontmatter")]
    RenameAlias {
        #[arg(help = "Note path, filename, or alias to update")]
        note: String,
        #[arg(help = "Existing alias text")]
        old: String,
        #[arg(help = "Replacement alias text")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename a heading and rewrite inbound heading links")]
    RenameHeading {
        #[arg(help = "Note path, filename, or alias containing the heading")]
        note: String,
        #[arg(help = "Existing heading text")]
        old: String,
        #[arg(help = "Replacement heading text")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename a block reference and rewrite inbound block links")]
    RenameBlockRef {
        #[arg(help = "Note path, filename, or alias containing the block reference")]
        note: String,
        #[arg(help = "Existing block reference id without the ^ prefix")]
        old: String,
        #[arg(help = "Replacement block reference id without the ^ prefix")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename a frontmatter property key across notes")]
    RenameProperty {
        #[arg(help = "Existing property key")]
        old: String,
        #[arg(help = "Replacement property key")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Reconcile typed relationships between alias annotations and frontmatter",
        subcommand
    )]
    Relationships(RefactorRelationshipsCommand),
    #[command(about = "Merge one tag into another across frontmatter and note bodies")]
    MergeTags {
        #[arg(help = "Source tag to replace")]
        source: String,
        #[arg(help = "Destination tag to write")]
        dest: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Apply a literal find/replace across notes selected by filters",
        after_help = REWRITE_COMMAND_AFTER_HELP
    )]
    Rewrite {
        #[arg(
            long = "where",
            help = "Typed property filter such as `status = done`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            conflicts_with = "filters",
            help = "Read note paths from stdin (one per line) instead of using --where filters"
        )]
        stdin: bool,
        #[arg(long, help = "Literal text to find")]
        find: String,
        #[arg(long, help = "Replacement text")]
        replace: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Move a note or attachment and safely rewrite inbound links")]
    Move {
        #[arg(
            help = "Existing source note or attachment path",
            required_unless_present = "stdin"
        )]
        source: Option<String>,
        #[arg(
            help = "Destination note or attachment path",
            required_unless_present = "stdin"
        )]
        dest: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["source", "dest"],
            help = "Read tab-separated `source<TAB>destination` pairs from stdin, one move per line"
        )]
        stdin: bool,
        #[arg(long, help = "Report rewrite changes without moving files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        name = "split-note",
        about = "Materialize heading sections as a link-safe wiki note tree"
    )]
    SplitNote {
        #[arg(help = "Source note path, filename, or alias")]
        source: String,
        #[arg(
            long,
            help = "Destination folder; defaults to a same-name folder beside the source note"
        )]
        destination: Option<String>,
        #[arg(
            long,
            default_value_t = 2,
            value_parser = clap::value_parser!(u8).range(1..=6),
            help = "First heading level to materialize as notes"
        )]
        from_level: u8,
        #[arg(
            long,
            value_parser = clap::value_parser!(u8).range(1..=6),
            help = "Deepest heading level to materialize; defaults to --from-level"
        )]
        through_level: Option<u8>,
        #[arg(
            long,
            help = "Retain the original source note in addition to the generated tree"
        )]
        keep_source: bool,
        #[arg(
            long,
            help = "Preserve links to missing source fragments against the root note and report warnings"
        )]
        preserve_missing_fragments: bool,
        #[arg(long, help = "Do not generate parent-to-child Contents lists")]
        no_navigation: bool,
        #[arg(long, help = "Report the complete plan without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        name = "folder-notes",
        about = "Convert folder notes to another configured layout"
    )]
    FolderNotes {
        #[arg(
            long,
            value_enum,
            requires = "from_name",
            help = "Source placement; defaults to the configured convention"
        )]
        from_placement: Option<FolderNotePlacementArg>,
        #[arg(
            long,
            requires = "from_placement",
            help = "Source filename stem/template, such as index, README, or {{folder_name}}"
        )]
        from_name: Option<String>,
        #[arg(long, value_enum, help = "Destination placement")]
        to_placement: FolderNotePlacementArg,
        #[arg(
            long,
            help = "Destination filename stem/template, such as index, README, or {{folder_name}}"
        )]
        to_name: String,
        #[arg(
            long,
            help = "Report planned moves and rewrites without modifying files"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Convert unambiguous plain-text note mentions into links")]
    LinkMentions {
        #[arg(help = "Optional note path, filename, or alias to update")]
        note: Option<String>,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        name = "link-titles",
        about = "Give untitled web links the titles of the pages they point to",
        after_help = LINK_TITLES_AFTER_HELP
    )]
    LinkTitles {
        #[arg(
            help = "Native note query DSL selecting the notes to update; defaults to every note",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(
            long = "query-json",
            help = "JSON note query payload; mutually exclusive with the positional query"
        )]
        query_json: Option<String>,
        #[arg(
            long,
            help = "Also replace authored link text, not only missing titles"
        )]
        overwrite: bool,
        #[arg(
            long = "url",
            value_name = "PREFIX",
            help = "Only links whose URL starts with PREFIX; repeatable"
        )]
        urls: Vec<String>,
        #[arg(
            long,
            conflicts_with = "no_autolinks",
            help = "Also title <https://...> autolinks (overrides [link_titles].autolinks)"
        )]
        autolinks: bool,
        #[arg(long, help = "Leave <https://...> autolinks as written")]
        no_autolinks: bool,
        #[arg(
            long,
            help = "Leave bare URLs as written (overrides [link_titles].bare_urls)"
        )]
        no_bare_urls: bool,
        #[arg(
            long,
            help = "Fetch titles and report the planned rewrites without modifying files"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Suggest link and merge opportunities from indexed notes",
        hide = true
    )]
    Suggest {
        #[command(subcommand)]
        command: SuggestCommand,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum ArtifactHierarchyArg {
    #[default]
    Auto,
    Markdown,
    Outline,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ArtifactCommand {
    #[command(about = "Inspect MDAF identity, members, capabilities, and diagnostics")]
    Inspect {
        #[arg(help = "MDAF directory or ZIP path")]
        artifact: PathBuf,
    },
    #[command(about = "Validate an MDAF artifact and exit non-zero on errors")]
    Validate {
        #[arg(help = "MDAF directory or ZIP path")]
        artifact: PathBuf,
    },
    #[command(about = "Import a validated MDAF artifact as a Markdown wiki tree")]
    Import {
        #[arg(
            long,
            default_value_t = 2048,
            help = "Keep smaller descendant section subtrees inline (source bytes); 0 splits every selected heading. First selected level is always retained."
        )]
        min_section_bytes: usize,
        #[arg(help = "MDAF directory or ZIP path")]
        artifact: PathBuf,
        #[arg(
            long,
            help = "Required new vault-relative destination folder for notes and assets"
        )]
        destination: String,
        #[arg(
            long,
            value_enum,
            default_value_t = ArtifactHierarchyArg::Auto,
            help = "Hierarchy authority: prefer an aligned outline when available, or force primary Markdown/outline.json"
        )]
        hierarchy: ArtifactHierarchyArg,
        #[arg(
            long,
            default_value_t = 2,
            value_parser = clap::value_parser!(u8).range(1..=6),
            help = "First hierarchy level to materialize as a note"
        )]
        from_level: u8,
        #[arg(
            long,
            value_parser = clap::value_parser!(u8).range(1..=6),
            help = "Last hierarchy level to materialize (defaults to one level deeper than --from-level, capped at 6)"
        )]
        through_level: Option<u8>,
        #[arg(long, help = "Do not append child navigation lists")]
        no_navigation: bool,
        #[arg(
            long,
            help = "Validate and report the import plan without writing files"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

pub(crate) const CALENDAR_COMMAND_AFTER_HELP: &str = "\
Examples:
  vulcan calendar inspect holidays.ics
  vulcan calendar expand work.ics --from 2026-12-01 --to 2027-01-01
  curl -s https://example.org/feed.ics | vulcan --output json calendar expand - --zone Europe/Berlin

  vulcan calendar list
  vulcan calendar refresh team-calendar
  vulcan calendar agenda --from 2026-12-01 --to 2026-12-08
  vulcan calendar free --minutes 60 --day-start 09:00 --day-end 17:00
  vulcan calendar tasks --source shopping
  vulcan calendar event standup@example.com

`inspect` and `expand` read one file (or `-` for stdin) and use no vault, cache,
or configuration. `expand` applies RRULE, RDATE, EXDATE, and overrides; floating
times and all-day dates are placed in `--zone`, which defaults to the system zone.

`list`, `refresh`, `agenda`, `free`, `tasks`, and `event` work on the vault's calendar sources: `[integrations.routes]`
with a `webcal`, `caldav`, or `carddav` connector, read into a device-local replica under `.vulcan/pim/`
and never written into the vault. `refresh` without names refreshes every enabled
source; `vulcan integration run --scheduled` refreshes the ones that are due.
`agenda`, `free`, and `tasks` read the replicas only: their results depend on when each source was
last refreshed on this device.";

pub(crate) const HEDGEDOC_COMMAND_AFTER_HELP: &str = "\
Examples:
  vulcan hedgedoc create Plan pad
  vulcan hedgedoc create Plan --alias q1-plan --permission limited
  vulcan hedgedoc open Plan --browser
  vulcan hedgedoc share Plan pad
  vulcan hedgedoc share Plan --daemon
  vulcan hedgedoc sessions
  vulcan hedgedoc stop Plan

Notes bind to HedgeDoc notes with HedgeSync's `hedgedoc` frontmatter property
(the profile's `property`). `create` publishes an unbound note's body as a new
HedgeDoc note and writes the binding; given a route, that route's state records
the pair as in sync. Routes (`vulcan integration run`) keep bound notes in sync
afterwards. `share` holds a live session on one bound note until Ctrl-C,
`--duration`, or `hedgedoc stop`; routes skip the note meanwhile. With
`--daemon` the running daemon holds it instead, until `hedgedoc stop`,
`--duration`, or the daemon stops. Profiles live
under [integrations.hedgedoc.profiles].";

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum HedgedocCommand {
    #[command(
        about = "Create a HedgeDoc note from an unbound note's body and bind the note to it"
    )]
    Create {
        #[arg(help = "Note to publish (path, file name, or alias)")]
        note: String,
        #[arg(
            value_name = "ROUTE",
            help = "HedgeDoc route whose profile to use and whose state records the note"
        )]
        route_name: Option<String>,
        #[arg(
            long,
            conflicts_with = "route_name",
            help = "HedgeDoc profile (when there are several)"
        )]
        profile: Option<String>,
        #[arg(
            long,
            help = "Name for the HedgeDoc note (needs FreeURL on the server)"
        )]
        alias: Option<String>,
        #[arg(
            long,
            value_parser = ["freely", "editable", "limited", "locked", "protected", "private"],
            help = "HedgeDoc permission for the new note (needs a signed-in session)"
        )]
        permission: Option<String>,
        #[arg(long, help = "Check the note without creating anything")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Print the URL of the HedgeDoc note a note is bound to")]
    Open {
        #[arg(help = "Bound note (path, file name, or alias)")]
        note: String,
        #[arg(
            value_name = "ROUTE",
            help = "HedgeDoc route whose profile to read the binding with"
        )]
        route_name: Option<String>,
        #[arg(
            long,
            conflicts_with = "route_name",
            help = "HedgeDoc profile (when there are several)"
        )]
        profile: Option<String>,
        #[arg(long, help = "Also open it in the default browser")]
        browser: bool,
    },
    #[command(
        about = "Hold a live session on a bound note: edits on either side reach the other within a moment"
    )]
    Share {
        #[arg(help = "Bound note (path, file name, or alias)")]
        note: String,
        #[arg(
            value_name = "ROUTE",
            help = "HedgeDoc route whose profile to use and whose last sync to merge from"
        )]
        route_name: Option<String>,
        #[arg(
            long,
            conflicts_with = "route_name",
            help = "HedgeDoc profile (when there are several)"
        )]
        profile: Option<String>,
        #[arg(
            long,
            value_name = "SECONDS",
            help = "Stop after this many seconds (default: until Ctrl-C or `hedgedoc stop`)"
        )]
        duration: Option<u64>,
        #[arg(
            long,
            help = "Have the running daemon hold the session (under the vault registration's permission profile) and return once it started"
        )]
        daemon: bool,
    },
    #[command(about = "List the live sessions on this vault's notes")]
    Sessions,
    #[command(about = "Stop the live session on a note, after it sends its last edits")]
    Stop {
        #[arg(help = "Shared note (path, file name, or alias)")]
        note: String,
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = 10,
            help = "How long to wait for the session to end"
        )]
        wait: u64,
    },
}

pub(crate) const CONTACT_COMMAND_AFTER_HELP: &str = "\
Examples:
  vulcan contact search kim
  vulcan contact search 030123 --source family
  vulcan contact show 5F2A3B1C-0D4E-4F5A-9B8C-7D6E5F4A3B2C
  vulcan contact import-vcf ~/Downloads/contacts.vcf --dry-run
  vulcan contact export-vcf 'from notes where organization = \"Acme\"' --to acme.vcf
  vulcan contact validate --fail-on-issues
  vulcan contact query

`search` and `show` read the vault's contact sources (`[integrations.routes]` with a
`carddav` connector) from their device-local replicas: run `vulcan calendar
refresh` first; they write nothing. `search` matches names, nicknames,
organizations, and email addresses, and phone numbers by digits.

`import-vcf`, `export-vcf`, `validate`, and `query` work on contact notes: ordinary
notes in `[contacts] folder` with contact keys, in Vulcan's plain keys or the VCF
Contacts plugin's (see docs/guide/contacts.md). `vulcan contacts` is an alias.";

const LINK_TITLES_AFTER_HELP: &str = "\
Notes:
  Link-title enrichment: bare URLs, empty labels (`[](url)`), labels that are their own URL,
  and leftover `[Fetching Title#...]` placeholders get the page's title (its `<title>`, else
  `og:title` or `twitter:title`), fetched once per URL under the permission profile's network
  rules. --overwrite also replaces authored labels. Code, images, wikilinks, reference
  definitions, and excluded URLs are skipped. A dry run fetches the titles to show them and
  writes nothing. Configure with `[link_titles]`; migrating from Obsidian's Auto Link Title
  plugin, `vulcan config import auto-link-title` copies its blacklist and maximum length.

Examples:
  vulcan refactor link-titles --dry-run
  vulcan refactor link-titles 'from notes where file.folder = \"Reading\"'
  vulcan refactor link-titles --url https://example.com/ --overwrite";

pub(crate) const CONTACT_IMPORT_AFTER_HELP: &str = "\
Reads vCard 3.0 and 4.0 files and writes one note per card in `[contacts] folder`.
A card whose UID matches a contact note updates that note: only its contact keys
and its notes section change, and it keeps its format. A card no note has the UID
of finds a person or contact note the way `contact show` does, by email address,
then by name (`matched_by`); several matches skip the card, and a note with a
different UID of its own is another contact. Other cards become new
notes named by `[contacts] filename`, in `--format` or `[contacts] format`; a name
already taken gets the next free one (`Ada Lovelace 2.md`) unless `--on-conflict`
says otherwise. Cards without a UID get a stable one derived from the card when
`[contacts] assign_uids` is on, so importing the same file again matches the same
notes. New people in native keys get `type: person`, the person schema's
marker. Inline photos become files under `[contacts] avatar_folder` with
`--avatars extract`.

Everything is planned before anything is written. A card that would lose
information (a label the format cannot hold, an unsupported character set)
is reported under `losses`, and the import refuses to write until you pass
`--accept-loss`. Use `--dry-run` to review the plan.

Migrating from Obsidian's VCF Contacts plugin: `--format vcf-contacts` (or
`[contacts] format`) writes its `KEY[index:TYPE].SUBKEY` keys, and
`vulcan config import vcf-contacts` copies its folder, tag, and default fields.";

/// The frontmatter layout of contact notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ContactFormatArg {
    /// Vulcan's plain keys: `name`, `email`, `phone`, `birthday`, ...
    Native,
    /// The VCF Contacts plugin's `KEY[index:TYPE].SUBKEY` keys.
    VcfContacts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ContactImportAvatarsArg {
    /// Write inline photos as files under `[contacts] avatar_folder`.
    Extract,
    /// Keep the photo's URL or `data:` URI in the note.
    Keep,
    /// Leave photos out.
    Omit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ContactExportAvatarsArg {
    /// Embed avatar attachments as `data:` URIs.
    #[default]
    Embed,
    /// Leave photos out.
    Omit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ContactConflictArg {
    /// Use the next free file name.
    #[default]
    Suffix,
    /// Leave the card out.
    Skip,
    /// Refuse the whole import.
    Fail,
}

/// Address lookup output for mail clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ContactLookupFormat {
    /// mutt/neomutt `query_command`: a status line, then
    /// `email<TAB>name<TAB>organization` lines.
    Mutt,
    /// aerc `address-book-cmd`: `email<TAB>name` lines.
    Aerc,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ContactCommand {
    #[command(about = "Find contacts by name, organization, email, or phone")]
    Search {
        #[arg(help = "Text to look for; empty lists every contact")]
        query: String,
        #[arg(long, help = "Only this contact source")]
        source: Option<String>,
        #[arg(long, default_value_t = 50, help = "Most contacts to return")]
        limit: usize,
        #[arg(
            long,
            help = "Answer from the replica without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
        #[arg(
            long,
            value_enum,
            help = "Print one `email<TAB>name` line per address for a mail client: `mutt` (query_command, after a status line) or `aerc` (address-book-cmd)"
        )]
        format: Option<ContactLookupFormat>,
    },
    #[command(about = "Show one contact by UID")]
    Show {
        #[arg(help = "The contact's UID")]
        uid: String,
        #[arg(long, help = "Only this contact source")]
        source: Option<String>,
        #[arg(
            long,
            help = "Answer from the replica without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
    },
    #[command(
        about = "Import vCard files into contact notes",
        after_help = CONTACT_IMPORT_AFTER_HELP
    )]
    ImportVcf {
        #[arg(
            required = true,
            value_name = "FILE",
            help = "vCard files to import; `-` reads standard input"
        )]
        files: Vec<PathBuf>,
        #[arg(
            long,
            value_enum,
            help = "Format of new notes (default: `[contacts] format`)"
        )]
        format: Option<ContactFormatArg>,
        #[arg(
            long,
            value_enum,
            help = "What to do with inline photos (default: `[contacts] avatars`)"
        )]
        avatars: Option<ContactImportAvatarsArg>,
        #[arg(
            long,
            value_enum,
            default_value_t = ContactConflictArg::Suffix,
            help = "When a new contact's file name is taken by another note"
        )]
        on_conflict: ContactConflictArg,
        #[arg(long, help = "Leave notes that match a card unchanged")]
        no_update: bool,
        #[arg(long, help = "Write even though some cards lose information")]
        accept_loss: bool,
        #[arg(long, help = "Report the plan without writing")]
        dry_run: bool,
        #[arg(long, help = "Do not auto-commit the written notes")]
        no_commit: bool,
    },
    #[command(about = "Export contact notes as one vCard 4.0 file")]
    ExportVcf {
        #[arg(
            help = "Note query DSL selecting notes; contacts among them are exported (default: every contact)",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(long = "query-json", help = "JSON note query payload")]
        query_json: Option<String>,
        #[arg(
            long,
            value_name = "FILE",
            help = "Write the vCard file here instead of standard output"
        )]
        to: Option<PathBuf>,
        #[arg(
            long,
            value_enum,
            default_value_t = ContactExportAvatarsArg::Embed,
            help = "What to do with avatar attachments"
        )]
        avatars: ContactExportAvatarsArg,
    },
    #[command(about = "Check contact notes: names, emails, dates, UIDs, avatars, and keys")]
    Validate {
        #[arg(
            help = "Note query DSL selecting notes to check (default: every contact)",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(long = "query-json", help = "JSON note query payload")]
        query_json: Option<String>,
        #[arg(long, help = "Return exit code 2 when an error is found")]
        fail_on_issues: bool,
    },
    #[command(about = "List contact notes with their contact details")]
    Query {
        #[arg(
            help = "Note query DSL selecting notes (default: every contact)",
            conflicts_with = "query_json"
        )]
        query: Option<String>,
        #[arg(long = "query-json", help = "JSON note query payload")]
        query_json: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum IntegrationBindingCommand {
    #[command(about = "List the bindings in readable notes")]
    List {
        #[arg(value_name = "ROUTE", help = "Only bindings on this route")]
        route_name: Option<String>,
        #[arg(long, help = "Only this note (vault-relative path)")]
        note: Option<String>,
    },
    #[command(
        about = "Show one note's bindings, including HedgeSync `hedgedoc` bindings and the routes tracking them"
    )]
    Show {
        #[arg(help = "Note (path, file name, or alias)")]
        note: String,
    },
    #[command(
        about = "Check bindings: malformed entries, unknown routes, conflicting claims, vanished items"
    )]
    Validate,
    #[command(about = "Add a binding to a note's frontmatter")]
    Add {
        #[arg(help = "Note to bind")]
        note: String,
        #[arg(value_name = "ROUTE", help = "Configured route name")]
        route_name: String,
        #[arg(help = "Immutable remote object ID (an event or contact UID for sources)")]
        remote_id: String,
        #[arg(
            long,
            default_value = "reference",
            value_parser = ["reference", "publication", "import", "mirror", "proxy"],
            help = "How the note relates to the remote object"
        )]
        relation: String,
        #[arg(long, help = "Remote object type, such as event, contact, or document")]
        remote_type: Option<String>,
        #[arg(long, help = "One occurrence of a recurring event (its RECURRENCE-ID)")]
        recurrence_id: Option<String>,
        #[arg(long, help = "Show the change without writing it")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Rewrite a HedgeDoc route's HedgeSync `hedgedoc` bindings as `vulcan.bindings` entries"
    )]
    Migrate {
        #[arg(value_name = "ROUTE", help = "HedgeDoc route whose notes to migrate")]
        route_name: String,
        #[arg(
            long,
            help = "Keep the HedgeSync property too, so the Obsidian HedgeSync plugin keeps working"
        )]
        keep_property: bool,
        #[arg(long, help = "Show the changes without writing them")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Remove a note's bindings to a remote object")]
    Remove {
        #[arg(help = "Note to change")]
        note: String,
        #[arg(value_name = "ROUTE", help = "Configured route name")]
        route_name: String,
        #[arg(help = "Remote object ID")]
        remote_id: String,
        #[arg(long, help = "Only the binding for this occurrence")]
        recurrence_id: Option<String>,
        #[arg(long, help = "Show the change without writing it")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CalendarFullCalendarCommand {
    #[command(about = "List the event notes of its local calendars and their native form")]
    List,
    #[command(
        about = "Rewrite its local event notes to the native `event` keys (it stops reading them)"
    )]
    Migrate {
        #[arg(long, help = "Show what would change")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Import its iCal and CalDAV calendars as calendar sources (never credentials)"
    )]
    ImportSettings {
        #[arg(long, help = "Show what would be imported")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CalendarTypesCommand {
    #[command(
        about = "Write `event.md` and `person.md` into the mdbase types folder; existing files are kept"
    )]
    Install {
        #[arg(long, help = "Show what would be written")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CalendarCommand {
    #[command(about = "Show the events, zones, and problems of an iCalendar file")]
    Inspect {
        #[arg(help = "iCalendar (.ics) file, or `-` for stdin")]
        file: PathBuf,
    },
    #[command(about = "List the occurrences of an iCalendar file in a time window")]
    Expand {
        #[arg(help = "iCalendar (.ics) file, or `-` for stdin")]
        file: PathBuf,
        #[arg(
            long,
            help = "Window start: a date (YYYY-MM-DD), a local date-time, or an RFC 3339 instant; default today"
        )]
        from: Option<String>,
        #[arg(
            long,
            help = "Window end (exclusive), in the same forms; default 30 days after --from"
        )]
        to: Option<String>,
        #[arg(
            long,
            help = "IANA zone for dates, local times, and floating events; default the system zone"
        )]
        zone: Option<String>,
        #[arg(
            long,
            default_value_t = 100_000,
            help = "Occurrences generated per recurring event before it is cut short"
        )]
        series_limit: usize,
    },
    #[command(about = "List the vault's calendar and contact sources and their replicas")]
    List,
    #[command(about = "Fetch calendar sources into their device-local replicas")]
    Refresh {
        #[arg(help = "Source (route) names; default every enabled source")]
        sources: Vec<String>,
    },
    #[command(about = "Show one event of a calendar source, with its overrides")]
    Event {
        #[arg(help = "The event's UID, as `calendar agenda` reports it")]
        uid: String,
        #[arg(long, help = "Only this calendar source")]
        source: Option<String>,
        #[arg(
            long,
            help = "Answer from the replica without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
    },
    #[command(
        about = "Turn new tasks of CalDAV task lists with `task_inbox` into TaskNotes, then complete or delete them on the server",
        long_about = "Run the task inbox of every CalDAV source with `task_inbox` (or the named ones): refresh the source unless --offline, write one TaskNote per new open task, bound to it with a `reference` binding, commit it as auto-commit says, and only then complete or delete the server task (`task_inbox.after`), conditional on its ETag. A device-local ledger keyed by the task UID makes reruns and crashes safe: a task never gets a second note. In a Git vault the server task waits until its note is committed. Recurring tasks are skipped. Live runs happen only on the route's `owner_device`, which also runs the inbox after every refresh; --dry-run plans without writing or contacting the server."
    )]
    Inbox {
        #[arg(help = "Sources to run; default every source with `task_inbox` that applies here")]
        sources: Vec<String>,
        #[arg(long, help = "Show what would be created and completed")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
        #[arg(long, help = "Use the replica as it is instead of refreshing first")]
        offline: bool,
    },
    #[command(
        about = "Create a meeting note from an event: bound to it, with attendees as [[Person]] links"
    )]
    MeetingNote {
        #[arg(help = "The event's UID, as `calendar agenda` reports it")]
        uid: String,
        #[arg(long, help = "Only this calendar source")]
        source: Option<String>,
        #[arg(
            long,
            help = "One occurrence of a recurring event: its `recurrence_id` from `calendar agenda`"
        )]
        occurrence: Option<String>,
        #[arg(long, help = "Folder for the note (default: Meetings)")]
        folder: Option<String>,
        #[arg(long, help = "Show the planned note without creating it")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
        #[arg(
            long,
            help = "Answer from the replica without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
    },
    #[command(about = "Read, migrate, and import the Full Calendar Remastered plugin's calendars")]
    FullCalendar {
        #[command(subcommand)]
        command: CalendarFullCalendarCommand,
    },
    #[command(about = "Install the starter mdbase `event` and `person` types")]
    Types {
        #[command(subcommand)]
        command: CalendarTypesCommand,
    },
    #[command(
        about = "List the tasks of the vault's task-list sources (CalDAV VTODO)",
        long_about = "List the tasks (VTODO) of every enabled calendar source the permission profile may read, or of --source alone, once per task: a recurring task appears as its earliest open instance within a year from now. Dated tasks come first, by due (else start) time, then undated ones by summary. These are the server's tasks, read from the device-local replicas (refreshing stale ones first unless --offline); they are never merged with the vault's TaskNotes, which `vulcan tasks` manages. JSON reports `reproducible: false` with each source's refresh time."
    )]
    Tasks {
        #[arg(long, help = "Only this calendar source")]
        source: Option<String>,
        #[arg(
            long,
            default_value = "open",
            help = "Which tasks: open, done (completed or cancelled), or all"
        )]
        status: String,
        #[arg(
            long,
            help = "IANA zone for all-day and floating times; default the system zone"
        )]
        zone: Option<String>,
        #[arg(
            long,
            help = "Answer from the replicas without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
    },
    #[command(
        about = "Find open slots of a given length in the calendar sources' merged agenda",
        long_about = "Find open slots of at least --minutes in a time window, over the merged agenda of every enabled calendar source the permission profile may read (or the named ones). Cancelled and transparent (TRANSP:TRANSPARENT) events do not take up time, nor do all-day events unless --all-day-busy is given. --day-start and --day-end limit the search to those local hours each day (an end before the start runs past midnight). Like `calendar agenda` it reads the device-local replicas, refreshing stale ones first unless --offline, and JSON reports `reproducible: false` with each source's refresh time."
    )]
    Free {
        #[arg(
            long,
            default_value_t = 30,
            help = "Shortest slot to report, in minutes"
        )]
        minutes: i64,
        #[arg(
            long,
            help = "Window start: a date (YYYY-MM-DD), a local date-time, or an RFC 3339 instant; default today"
        )]
        from: Option<String>,
        #[arg(
            long,
            help = "Window end (exclusive), in the same forms; default 7 days after --from"
        )]
        to: Option<String>,
        #[arg(
            long,
            help = "IANA zone for dates, local times, and floating events; default the system zone"
        )]
        zone: Option<String>,
        #[arg(long = "source", help = "Only this source; repeatable")]
        sources: Vec<String>,
        #[arg(
            long,
            requires = "day_end",
            help = "Only look from this local time (HH:MM) each day"
        )]
        day_start: Option<String>,
        #[arg(
            long,
            requires = "day_start",
            help = "Only look until this local time (HH:MM) each day"
        )]
        day_end: Option<String>,
        #[arg(long, help = "Let all-day events take up their days")]
        all_day_busy: bool,
        #[arg(
            long,
            default_value_t = 100_000,
            help = "Occurrences generated per recurring event before it is cut short"
        )]
        series_limit: usize,
        #[arg(
            long,
            help = "Answer from the replicas without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
    },
    #[command(about = "List the events of the vault's calendar sources in a time window")]
    Agenda {
        #[arg(
            long,
            help = "Window start: a date (YYYY-MM-DD), a local date-time, or an RFC 3339 instant; default today"
        )]
        from: Option<String>,
        #[arg(
            long,
            help = "Window end (exclusive), in the same forms; default 7 days after --from"
        )]
        to: Option<String>,
        #[arg(
            long,
            help = "IANA zone for dates, local times, and floating events; default the system zone"
        )]
        zone: Option<String>,
        #[arg(long = "source", help = "Only this source; repeatable")]
        sources: Vec<String>,
        #[arg(
            long,
            default_value_t = 100_000,
            help = "Occurrences generated per recurring event before it is cut short"
        )]
        series_limit: usize,
        #[arg(
            long,
            help = "Answer from the replicas without refreshing sources older than their `max_age_seconds`"
        )]
        offline: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TextBundleCommand {
    #[command(about = "Inspect a TextBundle directory or TextPack ZIP")]
    Inspect {
        #[arg(help = "TextBundle directory or TextPack ZIP path")]
        package: PathBuf,
    },
    #[command(about = "Validate a TextBundle directory or TextPack ZIP")]
    Validate {
        #[arg(help = "TextBundle directory or TextPack ZIP path")]
        package: PathBuf,
    },
    #[command(about = "Import a TextBundle or TextPack into a new vault folder")]
    Import {
        #[arg(help = "TextBundle directory or TextPack ZIP path")]
        package: PathBuf,
        #[arg(long, help = "Required new vault-relative destination folder")]
        destination: String,
        #[arg(long, help = "Validate and report without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Export one Markdown note as TextBundle or TextPack")]
    Export {
        #[arg(help = "Vault-relative Markdown note")]
        note: String,
        #[arg(
            long = "package",
            help = "Output path ending in .textbundle or .textpack"
        )]
        package_output: PathBuf,
        #[arg(long, help = "Plan and report without writing the package")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ExchangeCommand {
    #[command(about = "Exchange one Markdown document as TextBundle or TextPack")]
    Textbundle {
        #[command(subcommand)]
        command: TextBundleCommand,
    },
    #[command(about = "Exchange a complete Markdown wiki snapshot")]
    Wiki {
        #[command(subcommand)]
        command: WikiPackageCommand,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum WikiSourceLocatorsArg {
    #[default]
    Summary,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WikiPackageCommand {
    #[command(about = "Inspect a Wiki Bundle directory or Wiki Pack ZIP")]
    Inspect {
        #[arg(help = "Wiki Bundle directory or Wiki Pack ZIP path")]
        package: PathBuf,
    },
    #[command(about = "Validate a Wiki Bundle directory or Wiki Pack ZIP")]
    Validate {
        #[arg(help = "Wiki Bundle directory or Wiki Pack ZIP path")]
        package: PathBuf,
    },
    #[command(about = "Import a wiki package into a new vault folder")]
    Import {
        #[arg(help = "Wiki Bundle directory or Wiki Pack ZIP path")]
        package: PathBuf,
        #[arg(long, help = "Required new vault-relative destination folder")]
        destination: String,
        #[arg(
            long,
            value_enum,
            default_value_t = WikiSourceLocatorsArg::Summary,
            help = "Source-map detail copied into vulcan.source: summary (package, member, mapping count) or full (every span and locator)"
        )]
        source_locators: WikiSourceLocatorsArg,
        #[arg(long, help = "Validate and report without writing files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Export the vault as a complete wiki snapshot")]
    Export {
        #[arg(long = "package", help = "Output .wikibundle or .wikipack path")]
        package_output: PathBuf,
        #[arg(long, help = "Optional human-readable package title")]
        title: Option<String>,
        #[arg(long, help = "Plan and report without writing the package")]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FolderNotePlacementArg {
    Inside,
    Outside,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum AutomationCommand {
    #[command(about = "List saved reports that automation can run")]
    List,
    #[command(about = "Run saved reports, checks, and repairs for non-interactive workflows")]
    Run {
        #[arg(help = "Saved report names to run")]
        reports: Vec<String>,
        #[arg(
            long,
            visible_alias = "all",
            help = "Run every saved report definition in .vulcan/reports"
        )]
        all_reports: bool,
        #[arg(
            long,
            help = "Run an incremental scan before checks and report execution"
        )]
        scan: bool,
        #[arg(long, conflicts_with = "doctor_fix", help = "Include doctor results")]
        doctor: bool,
        #[arg(
            long,
            conflicts_with = "doctor",
            help = "Apply deterministic doctor fixes before reporting status"
        )]
        doctor_fix: bool,
        #[arg(long, help = "Verify cache invariants")]
        verify_cache: bool,
        #[arg(long, help = "Repair the FTS index from cached chunks")]
        repair_fts: bool,
        #[arg(
            long,
            help = "Return exit code 2 when completed checks still report issues"
        )]
        fail_on_issues: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SavedCreateCommand {
    #[command(
        about = "Persist a saved search definition in .vulcan/reports",
        after_help = SEARCH_COMMAND_AFTER_HELP
    )]
    Search {
        #[arg(help = "Saved report name")]
        name: String,
        #[arg(
            help = "Full-text query string; supports phrases, `OR`, `-term`, and inline tag:/path:/has: filters"
        )]
        query: String,
        #[arg(
            long = "where",
            help = "Typed property filter such as `status = done`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            value_enum,
            default_value_t = SearchMode::Keyword,
            help = "Search strategy to store"
        )]
        mode: SearchMode,
        #[arg(long, help = "Restrict matches to notes carrying the given tag")]
        tag: Option<String>,
        #[arg(
            long = "path-prefix",
            help = "Restrict matches to paths under this prefix"
        )]
        path_prefix: Option<String>,
        #[arg(long = "has-property", help = "Require a property key to be present")]
        has_property: Option<String>,
        #[arg(long, value_enum, help = "Override result ordering")]
        sort: Option<SearchSortArg>,
        #[arg(long, help = "Require case-sensitive matching for unscoped terms")]
        match_case: bool,
        #[arg(
            long = "context-size",
            default_value_t = 18,
            help = "Approximate snippet context size for each search hit"
        )]
        context_size: usize,
        #[arg(long, help = "Persist the query string as raw FTS5 syntax")]
        raw_query: bool,
        #[arg(
            long,
            help = "Enable typo-tolerant fallback when the saved search runs"
        )]
        fuzzy: bool,
        #[arg(long, help = "Optional saved report description")]
        description: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "Persist a saved property query definition in .vulcan/reports",
        after_help = NOTES_COMMAND_AFTER_HELP
    )]
    Notes {
        #[arg(help = "Saved report name")]
        name: String,
        #[arg(
            long = "where",
            help = "Filter expression such as `status = done`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            help = "Property key or file field (`file.path`, `file.name`, `file.ext`, `file.mtime`) to sort by"
        )]
        sort: Option<String>,
        #[arg(long, help = "Sort descending instead of ascending")]
        desc: bool,
        #[arg(long, help = "Optional saved report description")]
        description: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Persist a saved Bases evaluation definition in .vulcan/reports")]
    Bases {
        #[arg(help = "Saved report name")]
        name: String,
        #[arg(help = "Vault-relative path to the .base file to evaluate")]
        file: String,
        #[arg(long, help = "Optional saved report description")]
        description: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TemplateSubcommand {
    #[command(about = "List available templates from all configured sources")]
    List,
    #[command(about = "Display a template's raw contents and metadata")]
    Show {
        #[arg(help = "Template name or filename stem to display")]
        name: String,
    },
    #[command(about = "Insert a rendered template into an existing note")]
    Insert {
        #[arg(help = "Template name or filename stem")]
        template: String,
        #[arg(
            help = "Note path, filename, or alias to update; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[arg(long, conflicts_with = "append", help = "Insert after frontmatter")]
        prepend: bool,
        #[arg(
            long,
            conflicts_with = "prepend",
            help = "Append to the end of the note"
        )]
        append: bool,
        #[command(flatten)]
        render: TemplateRenderArgs,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Run the startup templates in `templates.startup_templates`, as Templater does when it starts",
        after_help = "Each template renders with itself as the target and run mode 5 (`tp.config.run_mode`); its output is discarded and only side effects such as `tp.file.create_new()` apply. A missing or failing template is reported and the next one still runs. A live run needs a trusted vault (`vulcan trust add`); `--dry-run` renders without side effects."
    )]
    RunStartup {
        #[arg(long, help = "Render the templates without applying side effects")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for notes the templates create")]
        no_commit: bool,
    },
    #[command(about = "Render a template without creating or editing files")]
    Preview {
        #[arg(help = "Template name or filename stem")]
        template: String,
        #[arg(
            long,
            help = "Target note path used for title/path/frontmatter context"
        )]
        path: Option<String>,
        #[command(flatten)]
        render: TemplateRenderArgs,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum NoteCommand {
    #[command(
        about = "Inspect one note's section and block outline",
        after_help = NOTE_OUTLINE_COMMAND_AFTER_HELP
    )]
    Outline {
        #[arg(help = "Note path, filename, or alias to inspect")]
        note: String,
        #[arg(
            long = "section",
            help = "Focus the outline on one semantic section id from `note outline`"
        )]
        section_id: Option<String>,
        #[arg(
            long,
            value_name = "N",
            help = "Limit descendants relative to the current outline scope"
        )]
        depth: Option<usize>,
    },
    #[command(
        about = "Flip or set one markdown checkbox line",
        after_help = NOTE_CHECKBOX_COMMAND_AFTER_HELP
    )]
    Checkbox {
        #[arg(help = "Note path, filename, or alias to update")]
        note: String,
        #[arg(
            long = "section",
            conflicts_with = "heading",
            help = "Limit the checkbox search to one semantic section id from `note outline`"
        )]
        section_id: Option<String>,
        #[arg(
            long,
            help = "Limit the checkbox search to one heading section by exact heading text"
        )]
        heading: Option<String>,
        #[arg(
            long = "block-ref",
            help = "Limit the checkbox search to one block by block reference id"
        )]
        block_ref: Option<String>,
        #[arg(
            long,
            help = "Limit the checkbox search to a 1-based line range such as 1-10, 50-, or -5"
        )]
        lines: Option<String>,
        #[arg(
            long,
            value_name = "LINE",
            help = "Edit one checkbox by its absolute 1-based line number"
        )]
        line: Option<usize>,
        #[arg(
            long,
            value_name = "N",
            conflicts_with = "line",
            help = "Edit the Nth checkbox in the current selection (1-based)"
        )]
        index: Option<usize>,
        #[arg(
            long,
            value_enum,
            default_value_t = NoteCheckboxState::Toggle,
            help = "Set the checkbox state explicitly or toggle it"
        )]
        state: NoteCheckboxState,
        #[arg(long, help = "Run non-blocking doctor-like diagnostics after editing")]
        check: bool,
        #[arg(
            long,
            help = "Report the planned checkbox edit without writing the file"
        )]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Read one note, optionally narrowed by selectors",
        after_help = NOTE_GET_COMMAND_AFTER_HELP
    )]
    Get {
        #[arg(help = "Note path, filename, or alias to read")]
        note: String,
        #[arg(
            long,
            value_enum,
            default_value_t = NoteGetMode::Markdown,
            help = "Return selected content as markdown or rendered HTML"
        )]
        mode: NoteGetMode,
        #[arg(
            long = "section",
            conflicts_with = "heading",
            help = "Extract one semantic section by id from `note outline`"
        )]
        section_id: Option<String>,
        #[arg(long, help = "Extract one heading section by exact heading text")]
        heading: Option<String>,
        #[arg(long = "block-ref", help = "Extract one block by block reference id")]
        block_ref: Option<String>,
        #[arg(long, help = "Select a 1-based line range such as 1-10, 50-, or -5")]
        lines: Option<String>,
        #[arg(long = "match", help = "Filter selected lines with a regex")]
        match_pattern: Option<String>,
        #[arg(long, default_value_t = 0, help = "Context lines around each match")]
        context: usize,
        #[arg(long, help = "Strip a leading YAML frontmatter block from the output")]
        no_frontmatter: bool,
        #[arg(long, help = "Print only the selected content without line numbers")]
        raw: bool,
        #[arg(
            long,
            help = "Replace Dataview, Tasks, and Bases embeds with their evaluated results"
        )]
        evaluate: bool,
        #[arg(
            long = "dataviewjs",
            value_enum,
            help = "How evaluation treats dataviewjs blocks [default: on if the vault is trusted, else static]"
        )]
        dataview_js: Option<DataviewJsArg>,
    },
    #[command(about = "Replace one note's contents from stdin or a file")]
    Set {
        #[arg(help = "Note path, filename, or alias to overwrite")]
        note: String,
        #[arg(long, help = "Read replacement content from a file instead of stdin")]
        file: Option<PathBuf>,
        #[arg(
            long,
            help = "Preserve the existing YAML frontmatter and only replace the body"
        )]
        no_frontmatter: bool,
        #[arg(
            long,
            help = "Run non-blocking doctor-like diagnostics after the write"
        )]
        check: bool,
        #[arg(
            long,
            value_name = "HASH",
            help = "Refuse with stale_content unless the note still has this content_hash (from `note get --output json`)"
        )]
        expected_hash: Option<String>,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Create a new note from optional stdin, explicit template, or configured creation trigger"
    )]
    Create {
        #[arg(help = "New relative note path to create")]
        path: String,
        #[arg(long, help = "Render a template before creating the note")]
        template: Option<String>,
        #[arg(
            long,
            value_name = "TEMPLATE",
            conflicts_with = "template",
            help = "Render a data template over --data for the note's frontmatter and body"
        )]
        data_template: Option<String>,
        #[arg(
            long,
            value_name = "FILE|-",
            requires = "data_template",
            help = "JSON data for --data-template: a file, or `-` to read it from stdin"
        )]
        data: Option<String>,
        #[arg(
            long,
            help = "Report the note that would be created without writing it"
        )]
        dry_run: bool,
        #[arg(
            long = "frontmatter",
            action = ArgAction::Append,
            help = "Add or override a top-level frontmatter key using key=value syntax"
        )]
        frontmatter: Vec<String>,
        #[arg(long, help = "Run non-blocking doctor-like diagnostics after creation")]
        check: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Append text to a note or under a heading")]
    Append {
        #[arg(
            allow_hyphen_values = true,
            value_name = "NOTE_OR_TEXT",
            help = "Note path, filename, or alias to update; or the text itself when --periodic is set"
        )]
        note_or_text: String,
        #[arg(
            allow_hyphen_values = true,
            value_name = "TEXT",
            help = "Text to append, or `-` to read from stdin"
        )]
        text: Option<String>,
        #[arg(
            long = "after-heading",
            visible_alias = "heading",
            conflicts_with_all = ["prepend", "append"],
            help = "Append under this exact heading, creating it if needed"
        )]
        heading: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["heading", "append"],
            help = "Insert after frontmatter instead of appending at the end"
        )]
        prepend: bool,
        #[arg(
            long,
            conflicts_with_all = ["heading", "prepend"],
            help = "Append to the end of the note (default)"
        )]
        append: bool,
        #[arg(
            long,
            value_enum,
            help = "Target a periodic note type instead of a named note"
        )]
        periodic: Option<NoteAppendPeriodicArg>,
        #[arg(long, requires = "periodic", help = "Reference date for --periodic")]
        date: Option<String>,
        #[arg(
            long = "var",
            action = ArgAction::Append,
            help = "Bind QuickAdd-style prompt variables using key=value syntax"
        )]
        vars: Vec<String>,
        #[arg(long, help = "Run non-blocking doctor-like diagnostics after append")]
        check: bool,
        #[arg(
            long,
            help = "Report the resulting note without writing it or creating a missing periodic note"
        )]
        dry_run: bool,
        #[arg(
            long,
            value_name = "HASH",
            help = "Refuse with stale_content unless the note still has this content_hash (from `note get --output json`)"
        )]
        expected_hash: Option<String>,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Bulk-set a frontmatter property on filtered notes or stdin-selected note paths"
    )]
    Update {
        #[arg(
            long = "where",
            help = "Filter expression such as `status = draft`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            conflicts_with = "filters",
            help = "Read note paths from stdin (one per line) instead of using --where filters"
        )]
        stdin: bool,
        #[arg(long, help = "Frontmatter property key to set")]
        key: String,
        #[arg(
            long,
            help = "New value for the property (YAML scalar or quoted string)"
        )]
        value: String,
        #[arg(long, help = "Report planned changes without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Bulk-remove a frontmatter property from filtered notes or stdin-selected note paths"
    )]
    Unset {
        #[arg(
            long = "where",
            help = "Filter expression such as `status = draft`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            conflicts_with = "filters",
            help = "Read note paths from stdin (one per line) instead of using --where filters"
        )]
        stdin: bool,
        #[arg(long, help = "Frontmatter property key to remove")]
        key: String,
        #[arg(long, help = "Report planned removals without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Find and replace inside a single note with guarded match counts")]
    Patch {
        #[arg(help = "Note path, filename, or alias to update")]
        note: String,
        #[arg(
            long = "section",
            conflicts_with = "heading",
            help = "Limit the patch to one semantic section id from `note outline`"
        )]
        section_id: Option<String>,
        #[arg(
            long,
            help = "Limit the patch to one heading section by exact heading text"
        )]
        heading: Option<String>,
        #[arg(
            long = "block-ref",
            help = "Limit the patch to one block by block reference id"
        )]
        block_ref: Option<String>,
        #[arg(
            long,
            help = "Limit the patch to a 1-based line range such as 1-10, 50-, or -5"
        )]
        lines: Option<String>,
        #[arg(long, help = "Literal text or /regex/ pattern to find")]
        find: String,
        #[arg(long, help = "Replacement text")]
        replace: String,
        #[arg(long, help = "Allow replacing more than one match")]
        all: bool,
        #[arg(long, help = "Run non-blocking doctor-like diagnostics after patching")]
        check: bool,
        #[arg(long, help = "Report the planned patch without writing the file")]
        dry_run: bool,
        #[arg(
            long,
            value_name = "HASH",
            help = "Refuse with stale_content unless the note still has this content_hash (from `note get --output json`)"
        )]
        expected_hash: Option<String>,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Delete a note and report inbound links that would become unresolved")]
    Delete {
        #[arg(help = "Note path, filename, or alias to delete")]
        note: String,
        #[arg(long, help = "Report dangling inbound links without deleting the file")]
        dry_run: bool,
        #[arg(
            long,
            value_name = "HASH",
            help = "Refuse with stale_content unless the note still has this content_hash (from `note get --output json`)"
        )]
        expected_hash: Option<String>,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename a note in place and rewrite inbound links")]
    Rename {
        #[arg(help = "Note path, filename, or alias to rename")]
        note: String,
        #[arg(
            help = "New note name in the same folder, or a full destination path to move elsewhere"
        )]
        new_name: String,
        #[arg(long, help = "Report rewrite changes without renaming the file")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Show summary metadata and graph stats for one note")]
    Info {
        #[arg(help = "Note path, filename, or alias to inspect")]
        note: String,
    },
    #[command(about = "Show git history scoped to one note")]
    History {
        #[arg(help = "Note path, filename, or alias to inspect")]
        note: String,
        #[arg(
            long,
            default_value_t = 10,
            help = "Maximum number of commits to return"
        )]
        limit: usize,
    },
    #[command(about = "List outgoing links for one note")]
    Links {
        #[arg(
            help = "Note path, filename, or alias to inspect; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "List inbound links pointing at one note")]
    Backlinks {
        #[arg(
            help = "Note path, filename, or alias to inspect; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Run doctor-style diagnostics against one note")]
    Doctor {
        #[arg(help = "Note path, filename, or alias to inspect")]
        note: String,
    },
    #[command(
        about = "Show one note's changes since git HEAD, the last scan, or a checkpoint",
        after_help = DIFF_COMMAND_AFTER_HELP
    )]
    Diff {
        #[arg(help = "Note path, filename, or alias to inspect")]
        note: String,
        #[arg(long, help = "Named checkpoint to compare against instead of git HEAD")]
        since: Option<String>,
    },
}

/// `vulcan doctor`'s Broken Links-style views over link issues.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct DoctorFilterArgs {
    #[arg(
        long,
        value_enum,
        conflicts_with = "fix",
        help = "Group link issues by the folder or file holding them, or by their target"
    )]
    pub group_by: Option<DoctorGroupBy>,
    #[arg(
        long = "code",
        value_name = "CODE",
        conflicts_with = "fix",
        help = "Keep only link issues with this code (repeatable); other sections are left out"
    )]
    pub codes: Vec<String>,
    #[arg(
        long,
        value_name = "PREFIX",
        conflicts_with = "fix",
        help = "Keep only issues in this note or folder, in every section"
    )]
    pub path: Option<String>,
    #[arg(
        long,
        value_name = "TARGET",
        conflicts_with = "fix",
        help = "Keep only link issues pointing at this target (case-insensitive); other sections are left out"
    )]
    pub target: Option<String>,
}

/// The systems `vulcan doctor --compat` reports compatibility with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DoctorCompat {
    Silverbullet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DoctorGroupBy {
    Folder,
    File,
    Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum NoteGetMode {
    #[default]
    Markdown,
    Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum NoteCheckboxState {
    #[default]
    Toggle,
    Checked,
    Unchecked,
}

impl From<NoteCheckboxState> for vulcan_app::checkbox::CheckboxState {
    fn from(state: NoteCheckboxState) -> Self {
        match state {
            NoteCheckboxState::Toggle => Self::Toggle,
            NoteCheckboxState::Checked => Self::Checked,
            NoteCheckboxState::Unchecked => Self::Unchecked,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TemplateEngineArg {
    Native,
    Templater,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NoteAppendPeriodicArg {
    Daily,
    Weekly,
    Monthly,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct TemplateRenderArgs {
    #[arg(
        long,
        value_enum,
        default_value_t = TemplateEngineArg::Auto,
        help = "Template engine to use: native, templater, or auto-detect"
    )]
    pub engine: TemplateEngineArg,
    #[arg(
        long = "var",
        action = ArgAction::Append,
        help = "Bind a template variable using key=value syntax"
    )]
    pub vars: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Command {
    #[command(about = "Inspect and validate an mdbase typed Markdown collection")]
    Mdbase {
        #[command(subcommand)]
        command: MdbaseCommand,
    },
    #[command(about = "Check a worldbuilding collection (the worldbuilding model's type pack)")]
    Wb {
        #[command(subcommand)]
        command: WbCommand,
    },
    #[command(about = "Initialize, scan, rebuild, repair, watch, and serve index state")]
    Index {
        #[command(subcommand)]
        command: IndexCommand,
    },
    #[command(about = "Initialize .vulcan/ state for a vault", hide = true)]
    Init(InitArgs),
    #[command(about = "Rebuild the cache from disk", hide = true)]
    Rebuild {
        #[arg(long, help = "Report rebuild scope without mutating the cache")]
        dry_run: bool,
    },
    #[command(about = "Repair derived indexes and cache structures", hide = true)]
    Repair {
        #[command(subcommand)]
        command: RepairCommand,
    },
    #[command(
        about = "Watch filesystem changes, run configured creation triggers, and refresh the cache",
        hide = true
    )]
    Watch {
        #[arg(
            long,
            default_value_t = 250,
            help = "Event coalescing window in milliseconds"
        )]
        debounce_ms: u64,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Serve local cache-backed HTTP APIs for repeated queries",
        hide = true
    )]
    Serve {
        #[arg(
            long,
            default_value = "127.0.0.1:3210",
            help = "Bind address for the local HTTP server"
        )]
        bind: String,
        #[arg(long, help = "Disable the background watcher refresh loop")]
        no_watch: bool,
        #[arg(
            long,
            default_value_t = 250,
            help = "Watcher debounce window in milliseconds when serve watch mode is enabled"
        )]
        debounce_ms: u64,
        #[arg(
            long,
            help = "Optional shared secret required in the X-Vulcan-Token header"
        )]
        auth_token: Option<String>,
    },
    #[command(about = "Scan the vault and update the cache", hide = true)]
    Scan {
        #[arg(long, help = "Force a full scan instead of incremental reconciliation")]
        full: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "List outgoing links for a note", hide = true)]
    Links {
        #[arg(
            help = "Note path, filename, or alias to inspect; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "List inbound links pointing at a note", hide = true)]
    Backlinks {
        #[arg(
            help = "Note path, filename, or alias to inspect; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(about = "Analyze the resolved note graph", after_help = GRAPH_COMMAND_AFTER_HELP)]
    Graph {
        #[command(subcommand)]
        command: GraphCommand,
    },
    #[command(
        about = "Search indexed note content",
        after_help = SEARCH_COMMAND_AFTER_HELP
    )]
    Search {
        #[arg(
            required_unless_present = "regex",
            help = "Full-text query string; supports phrases, `OR`, `-term`, and inline tag:/path:/has: filters"
        )]
        query: Option<String>,
        #[arg(
            long,
            conflicts_with = "query",
            help = "Run an explicit regex search without /pattern/ delimiters"
        )]
        regex: Option<String>,
        #[arg(
            long = "where",
            help = "Typed property filter such as `status = done`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            value_enum,
            default_value_t = SearchMode::Keyword,
            help = "Search strategy to use"
        )]
        mode: SearchMode,
        #[arg(long, help = "Restrict matches to notes carrying the given tag")]
        tag: Option<String>,
        #[arg(
            long = "path-prefix",
            help = "Restrict matches to paths under this prefix"
        )]
        path_prefix: Option<String>,
        #[arg(long = "has-property", help = "Require a property key to be present")]
        has_property: Option<String>,
        #[arg(long, value_enum, help = "Persist a non-default result ordering")]
        sort: Option<SearchSortArg>,
        #[arg(long, help = "Persist case-sensitive matching as the default")]
        match_case: bool,
        #[arg(
            long = "context-size",
            default_value_t = 18,
            help = "Approximate snippet context size for each search hit"
        )]
        context_size: usize,
        #[arg(long, help = "Treat the query string as raw FTS5 syntax")]
        raw_query: bool,
        #[arg(long, help = "Retry empty searches with typo-tolerant term expansion")]
        fuzzy: bool,
        #[arg(long, help = "Include the parsed search plan and score details")]
        explain: bool,
        #[arg(
            long,
            help = "Exit with code 1 when zero results are returned (useful in shell conditionals)"
        )]
        exit_code: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "List indexed tags across matching notes",
        after_help = TAGS_COMMAND_AFTER_HELP
    )]
    Tags {
        #[arg(long, help = "Include counts in human output")]
        count: bool,
        #[arg(
            long,
            value_enum,
            default_value_t = TagSortArg::Count,
            help = "Sort by tag usage count or by tag name"
        )]
        sort: TagSortArg,
        #[arg(
            long = "where",
            help = "Filter notes before aggregating tags; repeatable"
        )]
        filters: Vec<String>,
    },
    #[command(
        about = "List indexed property keys",
        after_help = PROPERTIES_COMMAND_AFTER_HELP
    )]
    Properties {
        #[arg(long, help = "Include counts in human output")]
        count: bool,
        #[arg(long, help = "Include observed value types in human output")]
        r#type: bool,
        #[arg(
            long,
            value_enum,
            default_value_t = PropertySortArg::Count,
            help = "Sort by property usage count or by property name"
        )]
        sort: PropertySortArg,
    },
    #[command(
        about = "Evaluate Dataview-compatible metadata and inline expressions",
        after_help = DATAVIEW_COMMAND_AFTER_HELP
    )]
    Dataview {
        #[command(subcommand)]
        command: DataviewCommand,
    },
    #[command(
        about = "Evaluate and list Tasks plugin queries against indexed tasks",
        after_help = TASKS_COMMAND_AFTER_HELP
    )]
    #[command(alias = "task")]
    Tasks {
        #[command(subcommand)]
        command: TasksCommand,
    },
    #[command(
        about = "Inspect indexed Kanban boards and cards",
        after_help = KANBAN_COMMAND_AFTER_HELP
    )]
    #[command(visible_alias = "board")]
    Kanban {
        #[command(subcommand)]
        command: KanbanCommand,
    },
    #[command(
        about = "Localize remote and data images into vault attachments, and merge duplicate or trash orphaned attachments",
        after_help = ASSETS_COMMAND_AFTER_HELP
    )]
    Assets {
        #[command(subcommand)]
        command: AssetsCommand,
    },
    #[command(
        about = "Check notes' language with a configured checker and apply accepted suggestions",
        after_help = LINT_COMMAND_AFTER_HELP
    )]
    Lint {
        #[command(subcommand)]
        command: LintCommand,
    },
    #[command(
        about = "Plan and reconcile generated folder-note navigation (Waypoint and Landmark)",
        after_help = NAVIGATION_COMMAND_AFTER_HELP
    )]
    Navigation {
        #[command(subcommand)]
        command: NavigationCommand,
    },
    #[command(
        about = "Test and inspect notifications sent over email",
        after_help = NOTIFY_COMMAND_AFTER_HELP
    )]
    Notify {
        #[command(subcommand)]
        command: NotifyCommand,
    },
    #[command(
        about = "Inspect JSON Canvas files and Excalidraw drawings: summaries, nodes, edges, file references, validation",
        long_about = "Inspect indexed JSON Canvas files (`.canvas`) and Excalidraw drawings (`.excalidraw` files and `.excalidraw.md` notes). With one, shows its summary; without one, lists them all. Canvas text nodes and drawing text are searchable; canvas file nodes and drawing element links and images are links, so both show in backlinks, the graph, and doctor (`broken_canvas_refs` for canvases).",
        args_conflicts_with_subcommands = true
    )]
    Canvas {
        #[arg(
            help = "Canvas or drawing to summarize (path, path without its extension, or unique name)"
        )]
        path: Option<String>,
        #[command(subcommand)]
        command: Option<CanvasCommand>,
    },
    #[command(
        about = "Evaluate Numerals calculator blocks and write their @[name::result] values",
        long_about = "Numerals-compatible calculator blocks (```math, math-plain, math-tex, math-highlight) and inline calculations (`#: 2 + 2`), evaluated with the bundled mathjs as the Obsidian Numerals plugin does. Turn them on with `[numerals] enabled = true` or `vulcan config import numerals`. Rendering shows results but never writes; `apply` writes the values of `@[name::result]` insertion lines."
    )]
    Numerals {
        #[command(subcommand)]
        command: NumeralsCommand,
    },
    #[command(
        about = "List and set Meta Bind input fields and write view results",
        long_about = "Meta Bind-compatible fields: `INPUT[type(args):target]` inputs, `VIEW[template][type:target]` views, and `BUTTON[id]` buttons, which `vulcan render`, `note get --evaluate`, and editors show with the values they bind to. Rendering never writes. `set` writes one bound value after checking it against every input bound to it, and `apply` writes the results of views that name a write-back target."
    )]
    Metabind {
        #[command(subcommand)]
        command: MetabindCommand,
    },
    #[command(
        about = "Evaluate and maintain Bases views",
        after_help = BASES_COMMAND_AFTER_HELP
    )]
    Bases {
        #[command(subcommand)]
        command: BasesCommand,
    },
    #[command(
        about = "Suggest link and merge opportunities from indexed notes",
        hide = true
    )]
    Suggest {
        #[command(subcommand)]
        command: SuggestCommand,
    },
    #[command(
        about = "Persist and run saved reports from .vulcan/reports",
        after_help = SAVED_COMMAND_AFTER_HELP
    )]
    Saved {
        #[command(subcommand)]
        command: SavedCommand,
    },
    #[command(
        about = "Capture and inspect named cache-state checkpoints",
        after_help = CHECKPOINT_COMMAND_AFTER_HELP
    )]
    Checkpoint {
        #[command(subcommand)]
        command: CheckpointCommand,
    },
    #[command(
        about = "Write static export artifacts derived from the cache",
        after_help = EXPORT_COMMAND_AFTER_HELP
    )]
    Export {
        #[command(subcommand)]
        command: ExportCommand,
    },
    #[command(about = "Publish vault-derived content to configured external targets")]
    Publish {
        #[command(subcommand)]
        command: PublishCommand,
    },
    #[command(about = "Pull explicitly scoped content from configured external targets")]
    Pull {
        #[command(subcommand)]
        command: PullCommand,
    },
    #[command(about = "Manage durable external-content routes")]
    Integration {
        #[command(subcommand)]
        command: IntegrationCommand,
    },
    #[command(about = "Inspect and manage configured Outline workspaces")]
    Outline {
        #[command(subcommand)]
        command: OutlineCommand,
    },
    #[command(
        about = "Inspect and import effective Vulcan configuration",
        after_help = CONFIG_COMMAND_AFTER_HELP
    )]
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    #[command(
        about = "Install bundled files for external agent harnesses",
        after_help = AGENT_COMMAND_AFTER_HELP
    )]
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    #[command(
        about = "List and read bundled or vault-defined assistant skills",
        after_help = SKILL_COMMAND_AFTER_HELP
    )]
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    #[command(
        about = "Open, inspect, and append to daily notes for any date",
        after_help = DAILY_COMMAND_AFTER_HELP
    )]
    Daily {
        #[command(subcommand)]
        command: Option<DailyCommand>,
    },
    #[command(
        about = "Open or create today's daily note",
        after_help = TODAY_COMMAND_AFTER_HELP
    )]
    Today {
        #[arg(long, help = "Create the note without opening it in the editor")]
        no_edit: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Inspect and mutate the vault git repository",
        after_help = GIT_COMMAND_AFTER_HELP
    )]
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    #[command(
        about = "Synchronize a vault's committed Git history across devices",
        after_help = SYNC_COMMAND_AFTER_HELP
    )]
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    #[command(
        about = "Install and manage editor integrations bundled with this binary",
        after_help = EDITOR_COMMAND_AFTER_HELP
    )]
    Editor {
        #[command(subcommand)]
        command: EditorCommand,
    },
    #[command(about = "Inspect or initialize this installation's device identity")]
    Device {
        #[command(subcommand)]
        command: DeviceCommand,
    },
    #[command(about = "List installation-wide device and recovery inventory")]
    Devices {
        #[command(subcommand)]
        command: DevicesCommand,
    },
    #[command(
        about = "Run and inspect the multi-wiki synchronization daemon",
        after_help = DAEMON_COMMAND_AFTER_HELP
    )]
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    #[command(
        about = "Manage the vaults registered on this device",
        after_help = VAULT_COMMAND_AFTER_HELP
    )]
    Vault {
        #[command(subcommand)]
        command: VaultCommand,
    },
    #[command(
        about = "Read and post in the vault's agent hub",
        long_about = "The agent hub is the vault's message board for agents and people: threads in the topics `[hub]` declares, and messages to roles (`@owner`), humans, connection grants and sessions. From the CLI you act as `cli@<device>` under the `--permissions` profile, or, with `--as-human <name>`, as a person the hub declares in `[hub.humans]`."
    )]
    Hub {
        #[command(subcommand)]
        command: HubCommand,
    },
    #[command(
        about = "Inspect and run the vault's scheduled jobs",
        long_about = "Inspect and run the jobs the vault schedules in `[[schedules.jobs]]` of .vulcan/config.toml. The daemon runs a job on the devices its `nodes` list, on its trigger; `vulcan schedule run` runs one now without the daemon. Every run is authorized first: under repository trust a job's `authority` profile must stay within this device's ceiling for the vault."
    )]
    Schedule {
        #[command(subcommand)]
        command: ScheduleCommand,
    },
    #[command(
        about = "Execute JavaScript inside the Vulcan runtime sandbox",
        after_help = RUN_COMMAND_AFTER_HELP
    )]
    Run {
        #[arg(help = "Script path or named script from .vulcan/scripts")]
        script: Option<String>,
        #[arg(
            long = "script",
            help = "Treat the positional argument as a script file path for shebang use"
        )]
        script_mode: bool,
        #[arg(
            long,
            short = 'e',
            value_name = "CODE",
            action = clap::ArgAction::Append,
            help = "Evaluate a JS expression and print the result (may be repeated)"
        )]
        eval: Vec<String>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Load and evaluate a JS file, then drop into the REPL"
        )]
        eval_file: Option<String>,
        #[arg(
            long,
            value_name = "DURATION",
            help = "Override the JS execution timeout (for example 500ms, 30s, or 2m)"
        )]
        timeout: Option<String>,
        #[arg(
            long,
            value_name = "LEVEL",
            value_parser = ["strict", "fs", "net", "none"],
            help = "Select the JS sandbox level"
        )]
        sandbox: Option<String>,
        #[arg(
            long,
            help = "Skip auto-loading .vulcan/scripts/startup.js even in trusted vaults"
        )]
        no_startup: bool,
    },
    #[command(about = "Build and inspect static websites from vault content")]
    Site {
        #[command(subcommand)]
        command: SiteCommand,
    },
    #[command(
        about = "Fetch and search external web content, and inspect web co-editing",
        after_help = WEB_COMMAND_AFTER_HELP
    )]
    Web {
        #[command(subcommand)]
        command: WebCommand,
    },
    #[command(about = "Check or update a manually installed Vulcan binary")]
    SelfUpdate {
        #[command(subcommand)]
        command: Option<UpdateCommand>,
    },
    #[command(
        about = "Render markdown from a file or stdin in the terminal",
        after_help = RENDER_COMMAND_AFTER_HELP
    )]
    Render(RenderArgs),
    #[command(
        about = "Open, list, and inspect periodic notes",
        after_help = PERIODIC_COMMAND_AFTER_HELP
    )]
    Periodic {
        #[command(subcommand)]
        command: Option<PeriodicSubcommand>,
        #[arg(help = "Configured period type to open when no subcommand is used")]
        period_type: Option<String>,
        #[arg(
            allow_hyphen_values = true,
            help = "Reference date for the period (defaults to today)"
        )]
        date: Option<String>,
        #[arg(long, help = "Create the note without opening it in the editor")]
        no_edit: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Report note, link, property, and embedding changes since a baseline",
        after_help = CHANGES_COMMAND_AFTER_HELP
    )]
    Changes {
        #[arg(
            long,
            help = "Compare against a named checkpoint instead of the previous scan"
        )]
        checkpoint: Option<String>,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "Show one note's changes since git HEAD, the last scan, or a checkpoint",
        after_help = DIFF_COMMAND_AFTER_HELP,
        hide = true
    )]
    Diff {
        #[arg(
            help = "Note path, filename, or alias to inspect; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
        #[arg(long, help = "Named checkpoint to compare against instead of git HEAD")]
        since: Option<String>,
    },
    #[command(
        about = "Append a quick capture entry to the configured inbox note",
        after_help = INBOX_COMMAND_AFTER_HELP
    )]
    Inbox {
        #[arg(help = "Text to append, or `-` to read from stdin")]
        text: Option<String>,
        #[arg(long, help = "Read appended text from a file")]
        file: Option<PathBuf>,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Create notes from templates or insert templates into existing notes",
        after_help = TEMPLATE_COMMAND_AFTER_HELP
    )]
    Template {
        #[command(subcommand)]
        command: Option<TemplateSubcommand>,
        #[arg(help = "Template name or filename stem")]
        name: Option<String>,
        #[arg(long, help = "List available templates")]
        list: bool,
        #[arg(long, help = "Output path for the new note")]
        path: Option<String>,
        #[command(flatten)]
        render: TemplateRenderArgs,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        name = "data-template",
        about = "Render data templates (the Knap language) over JSON data",
        after_help = DATA_TEMPLATE_COMMAND_AFTER_HELP
    )]
    DataTemplate {
        #[command(subcommand)]
        command: DataTemplateCommand,
    },
    #[command(
        about = "Run checks, repairs, and saved reports for CI and scripts",
        after_help = AUTOMATION_COMMAND_AFTER_HELP
    )]
    Automation {
        #[command(subcommand)]
        command: AutomationCommand,
    },
    #[command(
        about = "Open a persistent note browser TUI",
        after_help = BROWSE_COMMAND_AFTER_HELP
    )]
    Browse {
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Read and mutate one note with selector-aware CRUD commands",
        after_help = NOTE_COMMAND_AFTER_HELP
    )]
    Note {
        #[command(subcommand)]
        command: NoteCommand,
    },
    #[command(
        about = "Open a note in $VISUAL/$EDITOR and refresh the cache afterwards",
        after_help = EDIT_COMMAND_AFTER_HELP
    )]
    Edit {
        #[arg(
            help = "Note path, filename, or alias to edit; with --new, the new note path to create"
        )]
        note: Option<String>,
        #[arg(long, help = "Create a new note instead of resolving an existing one")]
        new: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Open a note in the Obsidian desktop app",
        after_help = OPEN_COMMAND_AFTER_HELP
    )]
    Open {
        #[arg(
            help = "Note path, filename, or alias to open; omit in a TTY session to pick interactively"
        )]
        note: Option<String>,
    },
    #[command(
        about = "Run vector indexing and similarity commands",
        after_help = VECTORS_COMMAND_AFTER_HELP
    )]
    Vectors {
        #[command(subcommand)]
        command: VectorsCommand,
    },
    #[command(
        about = "Move a note or attachment and safely rewrite inbound links",
        hide = true
    )]
    Move {
        #[arg(
            help = "Existing source note or attachment path",
            required_unless_present = "stdin"
        )]
        source: Option<String>,
        #[arg(
            help = "Destination note or attachment path",
            required_unless_present = "stdin"
        )]
        dest: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["source", "dest"],
            help = "Read tab-separated `source<TAB>destination` pairs from stdin, one move per line"
        )]
        stdin: bool,
        #[arg(long, help = "Report rewrite changes without moving files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Convert unambiguous plain-text note mentions into links",
        hide = true
    )]
    LinkMentions {
        #[arg(help = "Optional note path, filename, or alias to update")]
        note: Option<String>,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Apply a literal find/replace across notes selected by filters",
        after_help = REWRITE_COMMAND_AFTER_HELP,
        hide = true
    )]
    Rewrite {
        #[arg(
            long = "where",
            help = "Typed property filter such as `status = done`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            conflicts_with = "filters",
            help = "Read note paths from stdin (one per line) instead of using --where filters"
        )]
        stdin: bool,
        #[arg(long, help = "Literal text to find")]
        find: String,
        #[arg(long, help = "Replacement text")]
        replace: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Inspect the vault for broken or suspicious state",
        after_help = DOCTOR_COMMAND_AFTER_HELP
    )]
    Doctor {
        #[arg(long, help = "Apply deterministic local repairs")]
        fix: bool,
        #[arg(
            long,
            help = "Report planned repairs without mutating the vault or cache"
        )]
        dry_run: bool,
        #[arg(
            long,
            help = "Return exit code 2 when the final doctor summary still reports issues"
        )]
        fail_on_issues: bool,
        #[arg(
            long,
            value_enum,
            conflicts_with = "fix",
            help = "Report compatibility with another system instead: `silverbullet` lists what the vault's SilverBullet space folders hold that the two read differently"
        )]
        compat: Option<DoctorCompat>,
        #[command(flatten)]
        filter: DoctorFilterArgs,
    },
    #[command(
        about = "Set a frontmatter property on notes selected by query filters",
        after_help = "\
Filter syntax:
  Repeat --where to combine filters with AND.
  Form: <field> <operator> <value>

Examples:
  vulcan update --where 'status = draft' --key status --value done --dry-run
  vulcan ls --tag project | vulcan update --stdin --key status --value done
  vulcan update --where 'tags contains wip' --key reviewed --value true
  vulcan update --where 'file.path starts_with \"Archive/\"' --key archived --value true",
        hide = true
    )]
    Update {
        #[arg(
            long = "where",
            help = "Filter expression such as `status = draft`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            conflicts_with = "filters",
            help = "Read note paths from stdin (one per line) instead of using --where filters"
        )]
        stdin: bool,
        #[arg(long, help = "Frontmatter property key to set")]
        key: String,
        #[arg(
            long,
            help = "New value for the property (YAML scalar or quoted string)"
        )]
        value: String,
        #[arg(long, help = "Report planned changes without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Remove a frontmatter property from notes selected by query filters",
        after_help = "\
Filter syntax:
  Repeat --where to combine filters with AND.

Examples:
  vulcan unset --where 'status = draft' --key draft_notes --dry-run
  vulcan ls --tag project | vulcan unset --stdin --key due
  vulcan unset --where 'file.path starts_with \"Archive/\"' --key due",
        hide = true
    )]
    Unset {
        #[arg(
            long = "where",
            help = "Filter expression such as `status = draft`; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            conflicts_with = "filters",
            help = "Read note paths from stdin (one per line) instead of using --where filters"
        )]
        stdin: bool,
        #[arg(long, help = "Frontmatter property key to remove")]
        key: String,
        #[arg(long, help = "Report planned removals without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename a frontmatter property key across notes", hide = true)]
    RenameProperty {
        #[arg(help = "Existing property key")]
        old: String,
        #[arg(help = "Replacement property key")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Merge one tag into another across frontmatter and note bodies",
        hide = true
    )]
    MergeTags {
        #[arg(help = "Source tag to replace")]
        source: String,
        #[arg(help = "Destination tag to write")]
        dest: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Rename an alias inside one note's frontmatter", hide = true)]
    RenameAlias {
        #[arg(help = "Note path, filename, or alias to update")]
        note: String,
        #[arg(help = "Existing alias text")]
        old: String,
        #[arg(help = "Replacement alias text")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Rename a heading and rewrite inbound heading links",
        hide = true
    )]
    RenameHeading {
        #[arg(help = "Note path, filename, or alias containing the heading")]
        note: String,
        #[arg(help = "Existing heading text")]
        old: String,
        #[arg(help = "Replacement heading text")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(
        about = "Rename a block reference and rewrite inbound block links",
        hide = true
    )]
    RenameBlockRef {
        #[arg(help = "Note path, filename, or alias containing the block reference")]
        note: String,
        #[arg(help = "Existing block reference id without the ^ prefix")]
        old: String,
        #[arg(help = "Replacement block reference id without the ^ prefix")]
        new: String,
        #[arg(long, help = "Report planned rewrites without modifying files")]
        dry_run: bool,
        #[arg(long, help = "Suppress auto-commit for this invocation")]
        no_commit: bool,
    },
    #[command(about = "Inspect and maintain the SQLite cache", after_help = CACHE_COMMAND_AFTER_HELP)]
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    #[command(
        about = "Run a Vulcan query, Dataview DQL query, or --where shortcut query",
        after_help = QUERY_COMMAND_AFTER_HELP
    )]
    Query {
        #[arg(
            help = "Query string (Vulcan or DQL depending on --language); omit with --list-fields"
        )]
        dsl: Option<String>,
        #[arg(
            long,
            help = "JSON query payload; mutually exclusive with the positional DSL argument"
        )]
        json: Option<String>,
        #[arg(
            long = "where",
            help = "Shortcut note filter such as `status = done`; repeatable and combined with AND when no DSL/JSON query is supplied"
        )]
        filters: Vec<String>,
        #[arg(
            long,
            help = "Shortcut note sort key when no DSL/JSON query is supplied"
        )]
        sort: Option<String>,
        #[arg(
            long,
            help = "Shortcut descending sort flag when no DSL/JSON query is supplied"
        )]
        desc: bool,
        #[arg(
            long,
            help = "List available property keys and file.* fields for filters, sorts, and --fields"
        )]
        list_fields: bool,
        #[arg(
            long = "language",
            alias = "engine",
            value_enum,
            default_value_t = QueryEngineArg::Auto,
            help = "Query language: auto-detect (default), vulcan, or dql (Dataview)"
        )]
        engine: QueryEngineArg,
        #[arg(
            long,
            value_enum,
            default_value_t = QueryFormatArg::Table,
            help = "Result output format"
        )]
        format: QueryFormatArg,
        #[arg(long, help = "Restrict result paths with a glob such as Projects/**")]
        glob: Option<String>,
        #[arg(long, help = "Print the parsed query AST alongside the results")]
        explain: bool,
        #[arg(
            long,
            help = "Exit with code 1 when zero results are returned (useful in shell conditionals)"
        )]
        exit_code: bool,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "List note paths with query-style filters",
        after_help = "\
Thin alias for `vulcan query 'from notes' --format paths`.

Examples:
  vulcan ls
  vulcan ls --glob 'Projects/**'
  vulcan ls --where 'status = done'
  vulcan ls --tag project --format detail"
    )]
    Ls {
        #[arg(
            long = "where",
            help = "Typed property filter; repeatable and combined with AND"
        )]
        filters: Vec<String>,
        #[arg(long, help = "Restrict result paths with a glob such as Projects/**")]
        glob: Option<String>,
        #[arg(long, help = "Shorthand tag filter")]
        tag: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t = QueryFormatArg::Paths,
            help = "Result output format"
        )]
        format: QueryFormatArg,
        #[command(flatten)]
        export: ExportArgs,
    },
    #[command(
        about = "Apply vault-wide refactors and suggestion passes",
        after_help = REFACTOR_COMMAND_AFTER_HELP
    )]
    Refactor {
        #[command(subcommand)]
        command: RefactorCommand,
    },
    #[command(about = "Inspect, validate, and import Markdown Artifact Format packages")]
    Artifact {
        #[command(subcommand)]
        command: ArtifactCommand,
    },
    #[command(about = "Import and export portable Markdown package formats")]
    Exchange {
        #[command(subcommand)]
        command: ExchangeCommand,
    },
    #[command(
        about = "Inspect and expand iCalendar files, and read the vault's calendar sources",
        after_help = CALENDAR_COMMAND_AFTER_HELP
    )]
    Calendar {
        #[command(subcommand)]
        command: CalendarCommand,
    },
    #[command(
        about = "Contact notes and vCard import and export; search and show the vault's contact sources",
        visible_alias = "contacts",
        after_help = CONTACT_COMMAND_AFTER_HELP
    )]
    Contact {
        #[command(subcommand)]
        command: ContactCommand,
    },
    #[command(
        about = "Create and open HedgeDoc notes bound to vault notes",
        after_help = HEDGEDOC_COMMAND_AFTER_HELP
    )]
    Hedgedoc {
        #[command(subcommand)]
        command: HedgedocCommand,
    },
    #[command(
        about = "Show integrated command and concept documentation",
        after_help = HELP_COMMAND_AFTER_HELP
    )]
    Help {
        #[arg(long, help = "Search help topics and command docs by keyword")]
        search: Option<String>,
        #[arg(help = "Optional topic such as `query` or `note get`")]
        topic: Vec<String>,
    },
    #[command(
        about = "Describe the CLI schema and command surface",
        after_help = DESCRIBE_COMMAND_AFTER_HELP,
        hide = true
    )]
    Describe {
        #[arg(
            long,
            value_enum,
            default_value_t = DescribeFormatArg::JsonSchema,
            help = "Schema export format"
        )]
        format: DescribeFormatArg,
        /// Removed: tool packs no longer exist; rejected with an explanation.
        #[arg(long = "tool-pack", hide = true, num_args = 0.., value_delimiter = ',')]
        removed_tool_pack: Option<Vec<String>>,
        /// Removed: tool packs no longer exist; rejected with an explanation.
        #[arg(long = "tool-pack-mode", hide = true)]
        removed_tool_pack_mode: Option<String>,
    },
    #[command(
        about = "Generate shell completion scripts",
        after_help = COMPLETIONS_COMMAND_AFTER_HELP
    )]
    Completions {
        #[arg(help = "Shell to generate completions for")]
        shell: Shell,
    },
    /// Return dynamic completion candidates for a given context (newline-separated).
    ///
    /// Contexts include vault resources (note, template, saved-report), configured names
    /// (export-profile, outline-profile, integration-route, site-profile, permission-profile,
    /// config-alias, plugin), skills, and custom-tool argument metadata.
    #[command(hide = true)]
    Complete {
        #[arg(help = "Completion context")]
        context: String,
        #[arg(help = "Optional current token prefix", allow_hyphen_values = true)]
        prefix: Option<String>,
    },
    #[command(
        about = "Discover, register, and run JS lifecycle plugins",
        after_help = PLUGIN_COMMAND_AFTER_HELP
    )]
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    #[command(
        about = "List and run exposed skill command tools",
        after_help = TOOL_COMMAND_AFTER_HELP
    )]
    Tool {
        #[command(subcommand)]
        command: ToolCommand,
    },
    #[command(
        about = "Manage vault trust for startup scripts and plugin execution",
        after_help = TRUST_COMMAND_AFTER_HELP
    )]
    Trust {
        #[command(subcommand)]
        command: Option<TrustCommand>,
    },
    #[command(
        about = "Show vault overview: note count, cache size, git status, and config summary",
        after_help = STATUS_COMMAND_AFTER_HELP
    )]
    Status,
    #[command(
        about = "Serve the Language Server Protocol over stdio for editors",
        after_help = LSP_COMMAND_AFTER_HELP
    )]
    Lsp,
    #[command(
        about = "Serve MCP over stdio or Streamable HTTP, or manage named remotes and connections",
        after_help = MCP_COMMAND_AFTER_HELP
    )]
    Mcp {
        #[command(subcommand)]
        command: Option<McpCommand>,
        /// Removed: tool packs no longer exist; rejected with an explanation.
        #[arg(long = "tool-pack", hide = true, num_args = 0.., value_delimiter = ',')]
        removed_tool_pack: Option<Vec<String>>,
        /// Removed: tool packs no longer exist; rejected with an explanation.
        #[arg(long = "tool-pack-mode", hide = true)]
        removed_tool_pack_mode: Option<String>,
        #[arg(
            long,
            value_enum,
            default_value_t = McpTransportArg::Stdio,
            help = "MCP transport: local subprocess stdio or local/remote Streamable HTTP"
        )]
        transport: McpTransportArg,
        #[arg(
            long,
            default_value = "120s",
            help = "Maximum time allowed for one MCP request, for example 500ms, 30s, or 2m"
        )]
        request_timeout: String,
        #[arg(
            long,
            default_value = "127.0.0.1:8765",
            help = "Socket address for HTTP transport (ignored for stdio)"
        )]
        bind: String,
        #[arg(
            long,
            default_value = "/mcp",
            help = "HTTP endpoint path for Streamable HTTP transport (ignored for stdio)"
        )]
        endpoint: String,
        #[arg(
            long,
            help = "Token HTTP requests must send as `Authorization: Bearer <token>`"
        )]
        auth_token: Option<String>,
        /// Removed: direct OAuth on `vulcan mcp`; rejected with an explanation.
        #[command(flatten)]
        removed_oauth: RemovedMcpOAuthArgs,
    },
}

/// Flags of the removed direct OAuth modes of `vulcan mcp --transport http`
/// (Vulcan's issuer run directly, or an external OIDC provider). They are
/// still parsed, hidden, so using one gets an explanation rather than an
/// unknown-flag error: OAuth is served by named remotes now.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
pub struct RemovedMcpOAuthArgs {
    #[arg(long, hide = true)]
    pub public_url: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_issuer: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_audience: Vec<String>,
    #[arg(long, hide = true)]
    pub oauth_jwks_url: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_allowed_sub: Vec<String>,
    #[arg(long, hide = true)]
    pub oauth_allowed_email: Vec<String>,
    #[arg(long, hide = true)]
    pub oauth_local_client_id: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_local_redirect_uri: Vec<String>,
    #[arg(long, hide = true)]
    pub oauth_local_client_secret: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_local_approval_token: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_local_subject: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_local_email: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_dcr: bool,
    #[arg(long, hide = true)]
    pub oauth_dcr_allowed_redirect_host: Vec<String>,
    #[arg(long, hide = true)]
    pub oauth_indieauth_authorization_endpoint: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_indieauth_token_endpoint: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_indieauth_client_id: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_indieauth_redirect_uri: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_indieauth_me: Option<String>,
    #[arg(long, hide = true)]
    pub oauth_local_user: Vec<String>,
}

impl RemovedMcpOAuthArgs {
    /// Whether any removed flag was given.
    #[must_use]
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TrustCommand {
    #[command(about = "Mark the current vault as trusted")]
    Add,
    #[command(about = "Remove trust from the current vault")]
    Revoke,
    #[command(about = "List all trusted vault paths")]
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateChannelArg {
    Stable,
    Main,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AutomaticSyncPowerArg {
    Any,
    BatteryNotLow,
    Charging,
    BatteryNotLowAndCharging,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateNetworkArg {
    Any,
    Unmetered,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct UpdatePolicyArgs {
    #[arg(
        long,
        value_enum,
        help = "Network allowed for unattended update downloads (new schedules default to unmetered)"
    )]
    pub network: Option<UpdateNetworkArg>,
    #[arg(long, help = "Permit unattended updates when the battery is low")]
    pub allow_low_battery: bool,
    #[arg(long, help = "Require external power for unattended updates")]
    pub require_charging: bool,
    #[arg(
        long,
        help = "Defer when a required network or power reading is unavailable"
    )]
    pub defer_on_unknown: bool,
}

impl UpdateChannelArg {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Main => "main",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct UpdateChannelArgs {
    #[arg(
        long,
        value_enum,
        help = "Update channel; defaults to the binary's build channel"
    )]
    pub channel: Option<UpdateChannelArg>,
    #[arg(long, help = "Override the HTTPS update-channel metadata URL")]
    pub channel_url: Option<String>,
    #[arg(
        long,
        help = "Explicitly permit checksum-only metadata when no trusted signature is available"
    )]
    pub allow_unsigned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum UpdateCommand {
    #[command(about = "Check the selected channel without downloading or changing the binary")]
    Check {
        #[command(flatten)]
        channel: UpdateChannelArgs,
    },
    #[command(about = "Download, verify, and atomically replace this portable installation")]
    Apply {
        #[command(flatten)]
        channel: UpdateChannelArgs,
        #[arg(
            long,
            help = "Verify the complete update without replacing the executable"
        )]
        dry_run: bool,
        #[arg(
            long,
            help = "Explicitly permit reinstalling the same version or installing an older version"
        )]
        allow_downgrade: bool,
    },
    #[command(about = "Install, inspect, or remove an unattended update schedule")]
    Schedule {
        #[command(subcommand)]
        command: UpdateScheduleCommand,
    },
    #[command(about = "Run one unattended update cycle with daemon coordination")]
    Run {
        #[command(flatten)]
        channel: UpdateChannelArgs,
        #[command(flatten)]
        policy: UpdatePolicyArgs,
        #[arg(
            long,
            help = "Send a native desktop or Termux notification when the cycle fails"
        )]
        notify_on_failure: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum UpdateScheduleCommand {
    #[command(about = "Install or replace the native per-user update job")]
    Install {
        #[command(flatten)]
        channel: UpdateChannelArgs,
        #[command(flatten)]
        policy: UpdatePolicyArgs,
        #[arg(
            long,
            default_value = "03:00",
            help = "Local daily run time on Linux, macOS, and Windows (HH:MM)"
        )]
        at: String,
        #[arg(
            long,
            default_value_t = 24,
            help = "Approximate Android/Termux interval in hours (1-168)"
        )]
        android_period_hours: u32,
        #[arg(
            long,
            help = "Send a native notification when an unattended update fails"
        )]
        notify_on_failure: bool,
        #[arg(
            long,
            help = "Report the native scheduler plan without changing the system"
        )]
        dry_run: bool,
    },
    #[command(about = "Show the installed unattended update schedule")]
    Show,
    #[command(about = "Remove the native per-user update job")]
    Uninstall {
        #[arg(
            long,
            help = "Report the native removal plan without changing the system"
        )]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "vulcan",
    author,
    version = crate::build_version(),
    about = "Headless CLI for Obsidian-style vaults and Markdown directories",
    long_about = None,
    after_help = ROOT_AFTER_HELP,
    disable_help_subcommand = true
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        value_name = "NAME",
        conflicts_with = "root",
        help = "Registered vault to operate on, by ID (`vulcan vault list`) [env: VULCAN_VAULT]",
        long_help = "Registered vault to operate on, by its ID in this device's registry (`vulcan vault \
list`). Falls back to the VULCAN_VAULT environment variable. Use --root for a directory that is \
not registered, or -C to run from a directory and let discovery find its vault."
    )]
    pub vault: Option<String>,

    #[arg(
        long,
        global = true,
        value_name = "DIR",
        help = "Vault root directory, used as named [env: VULCAN_ROOT]",
        long_help = "Vault root directory, used as named without discovery. A directory holding a \
`.vulcan.toml` pointer (`vault = \"docs\"`) resolves to the vault it names. Falls back to the \
VULCAN_ROOT environment variable. Without --root, --vault, or either variable, Vulcan walks up \
from the current directory (without leaving the Git work tree or climbing into your home \
directory) to the first `.vulcan.toml` pointer or `.vulcan/` directory, then tries the \
`docs_dir` of an enclosing MkDocs project, then the current directory. `vulcan init` does not \
adopt an ancestor `.vulcan/` vault."
    )]
    pub root: Option<PathBuf>,

    #[arg(
        short = 'C',
        long = "directory",
        global = true,
        value_name = "DIR",
        help = "Run as if Vulcan was started in DIR",
        long_help = "Run as if Vulcan was started in DIR, like `git -C`: relative paths resolve \
from DIR and, without --root or --vault, the vault is discovered from DIR. An explicit -C \
ignores VULCAN_ROOT and VULCAN_VAULT. Repeated -C options each apply relative to the previous one."
    )]
    pub directory: Vec<PathBuf>,

    #[arg(
        long,
        global = true,
        value_enum,
        default_value_t = OutputFormat::Human,
        help = "Output format"
    )]
    pub output: OutputFormat,

    #[arg(
        long,
        global = true,
        value_enum,
        help = "Override automatic cache refresh mode for cache-backed commands"
    )]
    pub refresh: Option<RefreshMode>,

    #[arg(
        long,
        global = true,
        value_enum,
        env = "VULCAN_ROUTE",
        help = "Where routable reads run: direct, daemon, or auto [default: device config, else direct]",
        long_help = "Where routable reads (`query`, keyword `search`, `ls`, `tasks query`, and \
`graph stats|hubs|path`) run. `direct` reads the vault's cache in this process. `daemon` asks \
the running daemon, which answers from its retained index after confirming every earlier change \
is indexed, and fails when it cannot. `auto` asks the daemon when it hosts the vault and runs \
directly otherwise. Without this flag or VULCAN_ROUTE, the device's `[client] route` applies \
(`vulcan device config set-route`), else `direct`. Writes always run directly."
    )]
    pub route: Option<RouteMode>,

    #[arg(
        long,
        global = true,
        value_delimiter = ',',
        help = "Comma-separated field selection for list output"
    )]
    pub fields: Option<Vec<String>>,

    #[arg(
        long,
        global = true,
        help = "Embedding provider override for vector commands"
    )]
    pub provider: Option<String>,

    #[arg(
        long,
        global = true,
        help = "Restrict the command to a named permission profile"
    )]
    pub permissions: Option<String>,

    #[arg(
        long,
        global = true,
        help = "Edit a daemon.toml whose `managed_by` names configuration management; its next render reverts the edit"
    )]
    pub force_local_edit: bool,

    #[arg(long, global = true, help = "Maximum number of rows to return")]
    pub limit: Option<usize>,

    #[arg(
        long,
        global = true,
        default_value_t = 0,
        help = "Row offset for pagination"
    )]
    pub offset: usize,

    #[arg(
        long,
        short = 'v',
        global = true,
        action = ArgAction::Count,
        help = "Increase diagnostic output: -v verbose, -vv debug, -vvv trace",
        long_help = "Increase diagnostic output. Repeat for more detail: -v verbose, -vv debug, \
-vvv trace. Overrides VULCAN_VERBOSITY; --quiet wins over -v. Vulcan processes launched by this \
one (such as a detached daemon) inherit the level."
    )]
    pub verbose: u8,

    #[arg(
        long,
        short = 'q',
        global = true,
        action = ArgAction::SetTrue,
        env = "VULCAN_QUIET",
        help = "Suppress scan progress, warnings, and non-essential stderr output"
    )]
    pub quiet: bool,

    /// Default level from `VULCAN_VERBOSITY` when neither `-v` nor `-q` is given.
    #[arg(
        long = "verbosity-default",
        global = true,
        hide = true,
        env = VERBOSITY_ENV,
        value_parser = clap::value_parser!(Verbosity)
    )]
    pub verbosity_default: Option<Verbosity>,

    #[arg(
        long,
        global = true,
        action = ArgAction::SetTrue,
        help = "Suppress column headers in table/TSV output (useful for piping)"
    )]
    pub no_header: bool,

    #[arg(
        long,
        global = true,
        value_enum,
        default_value_t = ColorMode::Auto,
        env = "VULCAN_COLOR",
        help = "Control ANSI color output (auto respects NO_COLOR and TTY detection)"
    )]
    pub color: ColorMode,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// The invocation's diagnostic level, combining `-v`/`-q` with the
    /// `VULCAN_VERBOSITY` default. Thread this value instead of re-reading
    /// the raw flags.
    #[must_use]
    pub fn verbosity(&self) -> Verbosity {
        Verbosity::from_flags(
            self.verbose,
            self.quiet,
            self.verbosity_default.unwrap_or_default(),
        )
    }
}
