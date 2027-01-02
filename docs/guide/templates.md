# Templates

Vulcan renders note templates with two engines: a native engine for `{{date}}`-style variables
and QuickAdd tokens, and a Templater-compatible engine for `<% … %>` tags. `--engine auto` (the
default) switches to Templater when a template contains a tag. Dates and times (`{{date}}`,
`{{time}}`, `tp.date.*`, `tp.file.creation_date`, and inbox `{date}`/`{time}`) follow the device's
local time zone, as daily notes and Obsidian do; `{datetime}` and moment's `Z` carry the offset.

```bash
vulcan template --list                      # every template from all configured folders
vulcan template show meeting                # source, plus the inputs it asks for
vulcan template preview meeting --path Meetings/Kickoff
vulcan template meeting --path Meetings/Kickoff --var note_type=Idea
vulcan template insert meeting Projects/Alpha --var project=Vulcan
```

Templates live in `.vulcan/templates`, plus any folder configured for the Templater plugin, Obsidian
core templates, or QuickAdd (`quickadd.template_folder`); `vulcan config import --all` imports those
settings. A name found in several folders resolves in that order, with a warning.
A file named `*.knap.md` is a data template (see [Data templates](#data-templates)), not a note template, and is not indexed as a note.

## How Templater templates run

A template that needs JavaScript runs the way Templater runs it: as one async function. Text
becomes output, `<% expr %>` appends the awaited value of `expr`, and `<%* code %>` runs `code`
with `tR` holding the output so far. Because the template is one program:

- declarations, `if` blocks, and loops can span tags:

  ```markdown
  <%* if (tp.file.title.startsWith("20")) { -%>
  A dated note.
  <%* } else { -%>
  An undated note.
  <%* } -%>
  ```

- `await` behaves like JavaScript, including promises returned by user scripts;
- `-%>`/`<%-` trim one adjacent newline and `_%>`/`<%_` trim all adjacent whitespace.

Templates that only read `tp.file.*`, `tp.frontmatter.*`, `tp.date.*`, and similar values render
with the native interpreter, without starting the JavaScript runtime.

A template script that runs longer than `[js_runtime] default_timeout_seconds` (120 by default)
is stopped. Time spent waiting for you to answer a prompt does not count.

## Startup templates

Templater runs the templates listed under its "Startup templates" setting once when it starts.
Vulcan imports that list as `templates.startup_templates` (`vulcan config import templater`) and
runs it when you ask:

```sh
vulcan template run-startup --dry-run   # render them; side-effect APIs only report what they would do
vulcan template run-startup             # run them for their side effects
```

Each template renders as Templater renders it: the template file is both template and target,
`tp.config.run_mode` is `5`, and the output is discarded, so only side effects such as
`tp.file.create_new()` count. Notes a template creates are written in one checked batch under
the selected permission profile, refreshed, and auto-committed like other template writes
(`--no-commit` suppresses the commit). A template's own source is never rewritten. A missing or
failing template is reported, the next one still runs, and the command exits non-zero.

A live run needs a trusted vault (`vulcan trust add`), because nothing reviews what a startup
template does before it runs. Nothing runs startup templates automatically: neither the daemon
nor `vulcan serve` invokes them, and a vault schedule cannot yet, because scheduled code waits on
binding execution to an approved definition (roadmap 10.8). Run the command from your own
login script or editor hook if you want Templater's behavior.

## Prompts and `--var`

`tp.system.prompt()`, `tp.system.suggester()`, `tp.system.multi_suggester()`, and QuickAdd
`{{VALUE}}`/`{{VDATE}}` tokens get their answers, in order, from:

1. a `--var KEY=VALUE` binding;
2. an interactive terminal prompt, when both stdin and stderr are terminals. Servers (`serve`,
   `mcp`, `lsp`, `daemon`, `site`, `editor`) never prompt;
3. the call's default value.

When none of those answers a prompt, rendering stops with a `template_input_required` error
that names the exact `--var` key and, for suggesters, the available options. Nothing is
guessed.

| Call | `--var` key |
| --- | --- |
| `tp.system.prompt("Project name")` | `project_name` (or the exact text `"Project name"`) |
| `tp.system.prompt()` with no text | `prompt_1`, `prompt_2`, … in call order |
| `tp.system.suggester(…, …, false, "Note type")` | `note_type` (the placeholder) |
| `tp.system.suggester(…)` with no placeholder | `suggester_1`, `suggester_2`, … |
| `tp.system.multi_suggester(…)` with no title | `multi_suggester_N` |
| `{{VALUE:client}}` | `client` |

`vulcan template show NAME` lists the inputs a template asks for and their keys.

A suggester `--var` value may name an option label, the item itself (a string or a file path),
the label case-insensitively, or a 1-based option number. An unmatched value is an error that
lists the options. `multi_suggester` accepts a comma-separated list or a JSON array.

In a terminal, a suggester lists numbered options: type a number to choose, or text to filter.
Press Ctrl-D to cancel. A cancelled prompt returns `null`, as in Templater, unless the call
passed `throw_on_cancel`.

## Errors

Errors name the template, the line, and the JavaScript error, and show the failing line:

```text
template `.vulcan/templates/meeting.md` failed at line 4: ReferenceError: attendes is not defined
  4 | <% attendes.join(", ") %>
```

Errors from `tp.*` helpers name the helper (`tp.file.include(): File [[Missing]] doesn't
exist`), errors inside user scripts name the script function and file, and unsupported Obsidian
APIs fail by name (`app.commands is not available in Vulcan templates`). With `--output json`
the error carries a code: `template_input_required`, `template_syntax_error` (for example an
unclosed `<%`), `template_script_error`, or `template_script_timeout`.

## Compatibility

Supported Templater modules:

- `tp.date`: `now`, `tomorrow`, `yesterday`, `weekday`, with moment.js format tokens.
- `tp.file`: `title`, `content`, `tags`, `path(relative)`, `folder(absolute)`,
  `creation_date`, `last_modified_date`, `exists`, `find_tfile`, `include` (including
  `[[Note#Heading]]` and `[[Note#^block]]`), `create_new`, `move`, `rename`, `cursor`.
- `tp.frontmatter`, `tp.config`, `tp.hooks.on_all_templates_executed`.
- `tp.system`: `prompt`, `suggester`, `multi_suggester`, `clipboard`.
- `tp.web`: `request` (returns parsed JSON, or the value at a dotted path), `daily_quote`,
  `random_picture`. Hosts must be allowed by `[templates] web_allowlist`.
- `tp.user.*`: CommonJS scripts from `[templates] user_scripts_folder`, plus configured system
  command functions when `enable_system_commands` is on.
- `tp.obsidian`: `moment`, `normalizePath`, `htmlToMarkdown`, `parseYaml`, `stringifyYaml`,
  `requestUrl` and `request` (GET only), `Notice` (recorded as a diagnostic).
- `moment` (moment.js 2.30.1, as bundled with Obsidian) and `window.moment` are globals.

`tp.app` and the global `app` provide the Obsidian API calls templates commonly use:
`vault.getName`, `getMarkdownFiles`, `getFiles`, `getAbstractFileByPath`, `getFileByPath`,
`read`, `cachedRead`, `create`, `modify`, `process`, `adapter.exists`, `adapter.read`;
`metadataCache.getFileCache`, `getCache`, `getFirstLinkpathDest`; `workspace.getActiveFile`;
and `fileManager.processFrontMatter` and `generateMarkdownLink`. `getMarkdownFiles` reads the
cache, so run `vulcan scan` first in a new vault. `modify`, `process`, and `processFrontMatter`
can only change the note being rendered, and only inside `tp.hooks.on_all_templates_executed`,
after the template output exists. Anything else under `app` fails with its name.

Differences from Obsidian:

- `tp.file.path()` returns the filesystem path and `tp.file.path(true)` the vault-relative path.
  `tp.file.folder()` returns the folder's name and `tp.file.folder(true)` its vault-relative
  path. This matches Templater.
- `tp.file.create_new(template, …)` renders a `TFile` (for example from `tp.file.find_tfile`) as
  a template for the new note. A string is itself template content rendered for the new note.
- There is no editor: `tp.file.cursor()` is a no-op outside `vulcan editor` integrations,
  `tp.file.selection()` returns `""`, and `tp.file.cursor_append()` records a diagnostic.
- `<%+ %>` dynamic tags render once, when the template runs.
- `require()` is not available; Node and Obsidian modules cannot be loaded.
- `template preview` disables `create_new`, `move`, `rename`, and `app.vault.create`, and
  reports a diagnostic instead.

## Data templates

A data template renders JSON data it is given into Markdown. It is written in the Knap language
(upstream's `{{ }}` variables, `{% if %}`/`{% for %}`/`{% set %}` tags, and filters; the semantics
Vulcan matches are in `docs/design/knap.md`). Unlike a note template it has no vault context: no
`tp.*`, no dates of its own, no reads; it sees only the data.

```bash
vulcan data-template render book --data book.json             # print the Markdown
curl -s https://example.com/api/book | vulcan data-template render book --data -
vulcan data-template render book --data book.json --output json
vulcan data-template check book                               # parse and validate filters
vulcan note create Books/Dispossessed --data-template book --data book.json --dry-run
```

- **Finding a template.** `TEMPLATE` is a file path, a vault path, or a name in the
  `[data_templates] folder`, with or without `.knap.md`, `.knap`, or `.md`. Under a permission
  profile the template must be a vault file the profile may read.
- **Data.** A JSON object whose keys are the template's variables, from `--data FILE` or
  `--data -` (stdin). Without `--data` the template renders with no variables.
- **The report.** `--output json` prints `{"template", "language": "knap", "language_commit",
  "output", "errors", "warnings"}`. Errors carry upstream's codes (`PARSE_ERROR`,
  `UNKNOWN_FILTER`, `INVALID_FILTER_ARGUMENTS`, `FILTER_ERROR`, `LIMIT_EXCEEDED`, …, plus
  Vulcan's `UNSUPPORTED_FILTER`), a message, and a 1-based line and column; warnings add the
  filter's name. A parse error or an exceeded limit empties the output; other errors leave the
  rest in place. `render` and `check` exit 2 when they report an error.
- **Notes.** `note create --data-template` splits the rendered output into frontmatter and body
  and merges them with `--frontmatter` and stdin as a note template's output is merged. It goes
  through the ordinary create workflow (permissions, `--no-commit`, `--dry-run`) and creates
  nothing when the render reports an error. It excludes `--template` and creation triggers.
- **Scripts.** `vulcan.dataTemplate.render(template, data)` renders in `vulcan run` scripts and
  DataviewJS at every sandbox tier: it is pure and reads nothing. It returns the same report.
- **Indexing.** Files named `*.knap.md` or `*.knap` and every file in the `[data_templates]
  folder` are not indexed as notes, so template syntax never shows up in search, links, or tasks.

```toml
[data_templates]
folder = "Templates/Data"
max_output_length = 5000000  # UTF-16 code units
max_operations = 100000
max_depth = 100              # at most 256
allow_regex = true           # false: literal split, no regex replace
```

Every limit is at least 1 and never unbounded; an invalid value is reported when the
configuration loads and the default is used instead.
