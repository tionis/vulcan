# Editing notes together in the web app

The web app (`<endpoint>/app/`, served by the daemon's named listener or `vulcan mcp --transport
http`) edits notes live: several people, and agents, can work in one note at once, each seeing the
others' text and cursors as they type. The `.md` file stays the note: the shared text reaches it
through the same write path as any other edit, with your permissions, plugins, mdbase validation
and auto-commit. The contract is [`docs/specs/web-app.md`](../specs/web-app.md) §6, and the design
behind it [`docs/design/web-coediting.md`](../design/web-coediting.md).

## Opening the editor

A note's page has an **Edit** link beside History; it opens `<endpoint>/app/<vault>/e/<note
path>`. The editor shows the whole file, frontmatter included, as Markdown text. Undo
(Ctrl/Cmd-Z; redo with Ctrl/Cmd-Shift-Z or Ctrl-Y) reverts only your own edits, never someone
else's. **Done** goes back to the rendered note.

Under the title, the people in the note are listed (readers marked as reading), and everyone
else's cursor shows in the text with their name. Names are the server's: a person's name from
`[hub.humans.<name>]`, or an agent connection's client name; each gets a color by that name.

## Completion, preview and properties

While you type, the editor offers completions from the vault, asked of the server for the text you
see (unsaved edits included) and limited to what your profile may read:

- after `[[`: notes, aliases and attachments; after `[[Note#`: that note's headings; after
  `[[Note#^`: its block ids;
- after `#` (at the start of a line or after a space): tags;
- in the frontmatter: property keys, and the values a matching mdbase type allows (the type is
  matched against the frontmatter as you write it);
- after `[` inside a line: inline field keys (`key:: `).

Arrow keys pick, Enter or Tab accept, Escape closes; Ctrl-Space asks anywhere.

**Preview** shows the text rendered as the note's page will render it, beside the editor (below it
on a narrow window), following your typing after a short pause. It renders your own text, which is
why it needs write access to the note; links and embeds resolve against the vault as indexed.

**Properties** shows the note's frontmatter as a form: a text field, number, date, date and time,
checkbox, a choice list (the values an mdbase type allows), or a list of items (Enter adds one, ×
removes it) per property. The control follows a matching mdbase type's schema, then the vault's
property types (`.obsidian/types.json`), then the kind of values notes already hold. A value the
form cannot edit (a nested map, a block of text) is shown as written: edit it in the text. A form
edit changes only that property's lines, through the shared text: it merges with what anyone is
typing, reaches the others at once, and Ctrl/Cmd-Z undoes it. **New property** adds one (the list
suggests keys the vault uses), and the keys a matching mdbase type declares but the note lacks are
offered as buttons. Both toggles are remembered by the browser.

## The status line

| Status | Meaning |
|---|---|
| Saved | The file holds what you see. |
| Saving… | Your last edits are on the server and safe from a crash; the file follows about 2 seconds after typing stops (at most 30 seconds into continuous typing). |
| Offline, n unsaved changes | No connection. Keep typing: the editor reconnects by itself (sooner when the browser says it is online again) and merges your edits once, whatever the others did meanwhile. The page warns before you close it with changes the server has not confirmed; nothing is kept in the browser across a reload. |
| Not saved: … | The server has the text but could not write the file: a plugin or mdbase rule refused it, or the file keeps changing. It retries on the next change and every minute; the text is not lost. |
| Read only: … | You may read but not change the note now, and why (below). |

## When the note is read-only

- **Your access does not include changing this note:** your profile may read it but not write
  it. You still see others' edits live.
- **HedgeDoc is editing this note** (or another Vulcan process, or an editor's live session): a
  note is co-edited in one place at a time. While a `vulcan hedgedoc share` holds it, the app
  shows the rendered note, kept current as the share writes it, and opens the editor once the
  share ends. The page never shows the HedgeDoc address.
- **Nobody is editing this note now:** a reader opening a note no editor has open sees it
  rendered; the editor appears when someone starts editing.
- **The note was moved or deleted outside Vulcan:** see below.

## When your copy cannot be merged any more

A tab that was away for long (a laptop asleep for a day, a listener that was reset) may come back
to a note that was edited in a later session. If everything you typed had reached the server and
the old session's text reached the file, the editor simply reloads the current note. Otherwise it
cannot know which of your edits made it, so it never merges automatically: your text stays in the
editor, and you choose **Save my version as a copy** (a new note `<name> (offline copy <date>
<time>).md` beside the original, to compare and merge by hand) or **Discard my version**.

A note over the size limit (1 MiB by default, `[web] collab_max_note_bytes`), a file that is not
UTF-8, or a file that is not a note opens read-only with the reason; if it grew past the limit
while open, save your text as a copy.

## Moves, deletes, and files that disappear

Moving or renaming a note in Vulcan (the app's Move, `vulcan note move`, an agent's `note_move`)
flushes the open document first, and open editors follow the note to its new path. Deleting it
closes the editors after the text is flushed.

When a note is renamed or moved outside Vulcan (by Git sync, Syncthing, a file manager, `mv`),
the editors follow it too: for ten seconds after the file disappears Vulcan looks for a note
holding exactly the text last saved, and if there is exactly one, the editor moves to it with
everything typed meanwhile. Saving pauses during those seconds. A note edited in the same moment
as it was renamed, or copied as well as renamed, cannot be told apart and is not followed.

When the file disappears any other way (deleted in Obsidian, by Git, by a shell), the editors turn
read-only and keep the text. **Recreate here** writes it back as the note at its old path and
editing goes on; **Save my version as a copy** keeps it under a new name instead. Text that is
never recreated becomes a recovery record (below).

## Agents writing to open notes

An agent's `note_patch`, `note_set` or any other write to the file of an open note is merged
into the editors within a quarter second, like any outside change: people see it arrive as an
edit, and nobody's typing is lost. The agent's own reads (`note_get`) and `expected_hash` see the
file, which can lag the editors by the quiet period (2 to 30 seconds); the merge makes that safe.

## Crashes and recovery records

Every edit is logged on the listener's device before the editor is told it is safe, so a crash or
a killed listener loses nothing acknowledged: when it starts again, open editors reconnect and
the file catches up. The logs live in Vulcan's device state, never in the vault, and are never
synchronized.

Text that cannot reach its note (an orphan nobody recreated, a document that could not be written
for 24 hours, a crash whose last write Vulcan cannot be sure of) is kept as a **recovery record**,
never dropped:

```sh
vulcan doctor                                   # collab-recovery, collab-unflushed, collab-quota
vulcan web collab recoveries                    # list the records
vulcan web collab recoveries --restore <id>     # write it back as a note, then delete the record
vulcan web collab recoveries --discard <id>     # delete it
```

Restoring writes the note at its old path when nothing is there, else beside it as `<name>
(recovered <date>).md`. Records count against the co-editing quota (256 MiB per vault by default,
`[web] collab_quota_mib`); while it is full, no new note can be opened for editing.

## Settings

All under `[web]` in the vault's configuration (see the [configuration
reference](../reference/config.md)): `collab_max_note_bytes` (1 MiB), `collab_max_documents`
(64 notes open at once per vault), `collab_max_connections` (128 editors per listener),
`collab_park_hours` (24: how long a closed note's session can be resumed) and
`collab_quota_mib` (256).
