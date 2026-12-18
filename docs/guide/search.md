# Search syntax

`vulcan search`, MCP `search`, the REST API and the web app's search palette share one query
grammar, modelled on Obsidian's search. Words, phrases and regular expressions match note text;
filters select notes by path, name, tag or property; both combine freely with `OR`, `-` and
parentheses.

| Query | Matches |
| --- | --- |
| `sync engine` | sections containing both words |
| `"release notes"` | the exact phrase |
| `alpha OR beta` | either word |
| `-draft` | leaves out what matches; alone, notes without the word |
| `(alpha OR beta) release` | groups terms and filters |
| `/\d{4}-\d{2}/` | a regular expression over the body |
| `path:wiki/Arch` | notes whose vault path contains the text (case-insensitive) |
| `file:roadmap` | notes whose file name contains the text |
| `tag:project` or `tag:#project` | notes with the tag or one nested under it (`project/alpha`) |
| `[status]` | notes that have the property |
| `[status:done]`, `[status:done OR draft]` | notes whose property has the value |
| `content:"release notes"` | the body only, not titles or aliases |
| `line:(mix flour)` | all of it on one line |
| `section:(dog cat)` | all of it under one heading |
| `task:write`, `task-todo:write`, `task-done:ship` | a task line, an open task, a completed task |
| `match-case:API`, `ignore-case:api` | case-sensitive or case-insensitive matching |

## Combining filters

Filters are parts of the expression like words. They negate (`-path:archive`, `-tag:draft`,
`-[status]`), combine (`tag:project tag:alpha` needs both tags), take quoted values and values
with slashes (`path:"My Folder/Sub"`), and apply to each term of a group
(`path:(wiki OR docs)`). A query may consist of filters only: `tag:project -path:archive` lists
the matching notes.

Scope operators (`line:`, `section:`, `task:` and its variants) and `content:` take text, not
filters: move a filter outside the group, as in `path:wiki line:(mix flour)`.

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

## The web app

The search palette (Ctrl+K or Cmd+K, or `/` outside a text field) matches titles, aliases and
headings as you type, with full-text results grouped by note below. Typing an operator switches
to query mode: Tab completes tags, folders, files, property keys and values from the pages you
can read, Enter opens the highlighted result, and Ctrl+Enter opens the results page
(`/app/<vault>/search?q=…`), which can be linked.
