# Search syntax

`vulcan search`, MCP `search`, the REST API and the web app's search palette share one query
grammar, modelled on Obsidian's search. Words, phrases and regular expressions match note text;
filters select notes by path, name, tag or property; both combine freely with `OR`, `-` and
parentheses.

| Query | Matches |
| --- | --- |
| `sync engine` | sections containing both words |
| `"release notes"` | the exact phrase |
| `alpha OR beta` | either word (only uppercase `OR`; `or` is a word) |
| `engi*` | words starting with the text (two characters or more before `*`; `a*` is the word `a`, with a warning) |
| `-draft` | leaves out notes containing the word anywhere; alone, notes without it |
| `(alpha OR beta) release` | groups terms and filters |
| `/\d{4}-\d{2}/` | a regular expression over the body (it ends at a `/` before a space, `)` or the end, so `/usr/bin` is text) |
| `path:wiki/Arch` | notes whose vault path contains the text (case-insensitive) |
| `file:roadmap` | notes whose file name contains the text |
| `type:canvas`, `type:excalidraw`, `type:note` | only canvases (their text nodes), only Excalidraw drawings (`.excalidraw` files and `.excalidraw.md` notes, by name), or only Markdown notes (drawing notes included); filters such as `path:` cover canvases and drawings too |
| `tag:project` or `tag:#project` | notes with the tag or one nested under it (`project/alpha`) |
| `[status]` | notes that have the property |
| `[status:done]`, `[status:done OR draft]` | notes whose property has the value |
| `content:"release notes"` | the body only, not titles or aliases |
| `line:(mix flour)` | all of it on one line |
| `section:(dog cat)` | all of it under one heading |
| `task:write`, `task-todo:write`, `task-done:ship` | a task line, an open task, a completed task |
| `match-case:API`, `ignore-case:api` | case-sensitive or case-insensitive matching |

Each hit carries `document_type`: `canvas` for a `.canvas` file, `excalidraw` for a `.excalidraw`
file or `.excalidraw.md` note, `note` otherwise, decided by name as `type:` decides. MCP `search`'s
concise rows name it only for canvases and drawings.

## Combining filters

Filters are parts of the expression like words. They negate (`-path:archive`, `-tag:draft`,
`-[status]`), combine (`tag:project tag:alpha` needs both tags), take quoted values and values
with slashes (`path:"My Folder/Sub"`), and apply to each term of a group
(`path:(wiki OR docs)`). A query may consist of filters only: `tag:project -path:archive` lists
the matching notes, one hit each, including notes with no text (empty or frontmatter only).

Exclusions work on whole notes, as in Obsidian: `overview -release` leaves out a note that
mentions "release" in any section, not only sections without it. Inside a scope an exclusion
stays within the scope: `line:(mix -flour)` finds a line with "mix" and without "flour".

Scope operators (`line:`, `section:`, `task:` and its variants) and `content:` take text, not
filters: move a filter outside the group, as in `path:wiki line:(mix flour)`.

## Limits

A query may be at most 4,096 bytes long, nest parentheses at most 64 deep, and hold at most 64
terms, phrases, regular expressions and filters (`OR` does not count). Past a limit the query is
refused with a suggestion. The web palette ranks at most 2,000 matching sections per query and
says when it stopped (`capped`).

## Errors and warnings

A query that cannot be parsed is refused with the reason, where it went wrong, and a
suggestion, such as "missing closing `)`" with "add a closing `)`", or "`tag:` needs a value"
with an example. An unknown `word:` prefix is searched as text with a warning such as
"did you mean `path:` instead of `paht:`?".

## Differences from Obsidian

- Words are matched within one indexed chunk (a section, or part of a long one), not anywhere
  in the note: `dog cat` finds sections that contain both, not a note with `dog` under one
  heading and `cat` under another. There is no whole-note conjunction yet.
- `block:` is parsed (blank-line-separated paragraphs) but list items are not split into
  blocks, so it is left out of the palette's hints.
- `[prop:value]` compares values for equality as `--where 'prop = value'` does, not as a
  substring.
- The CLI's `--tag` flag matches the tag exactly; the inline `tag:` operator also matches nested
  tags.

## Changes for CLI and MCP search

The grammar rewrite (December 2026) changed these results of `vulcan search` and MCP `search`:

- A query of filters only (`[status:done]`, `file:Overview`, `tag:project`) returns one hit per
  note, not one per section, and finds notes without indexed text.
- `path:` matches a substring of the vault path, case-insensitively (it was a prefix), so
  `path:Architecture` finds `wiki/Architecture/…`.
- `tag:` also matches nested tags (`tag:project` finds `project/alpha`); `tag:project/` with a
  trailing slash matches nothing. The `--tag` option still matches exactly.
- An inline `path:` and the `--path-prefix` option both apply (they are ANDed; the option used
  to win).
- `-word` beside other words excludes notes, not sections (see above).
- Only uppercase `OR` is the operator; lowercase `or` is searched as a word, and between two
  terms it brings the warning "`or` is searched as a word; use `OR`".
- A leading `/` without a closing `/` before a space or the end is text, not a regex.

## The web app

The search palette (Ctrl+K or Cmd+K, or `/` outside a text field) matches titles, aliases and
headings as you type, with full-text results grouped by note below; the word being typed
matches as a prefix. Typing an operator switches
to query mode: Tab completes tags, folders, files, property keys and values from the pages you
can read, Enter opens the highlighted result, and Ctrl+Enter opens the results page
(`/app/<vault>/search?q=…`), which can be linked.
