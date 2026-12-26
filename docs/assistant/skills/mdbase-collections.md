---
name: mdbase-collections
description: Inspect, query, and safely edit an mdbase typed-Markdown collection (a folder with mdbase.yaml), including saved views and effective schemas.
version: 26
tools:
  - help
  - wb_check
  - wb_explain
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# mdbase Collections

## When to Use This Skill

Use this skill when the vault (or a folder you work in) contains `mdbase.yaml`: its records are
typed by `_types/*.md` files, validated by JSON Schema, and queried with CEL. Ordinary notes outside
the collection keep their normal Vulcan behavior; use the other skills for them.

## Recommended Flow

1. Orient: `vulcan mdbase status --output json` (counts and registry health), then
   `vulcan mdbase types --output json`. `vulcan help mdbase` is the reference.
2. Before writing records of a type, read its shape: `vulcan mdbase schema <type>... --output json`
   lists each field's declaring types, persisted-required rule, read default, and `editable` flag,
   plus `conflicts` and `required_features`.
3. Read: `vulcan mdbase read <path> --metadata --output json` for one record's types, frontmatter,
   and diagnostics; add `--source` only when the exact text matters.
4. Query: write the canonical query to a file and run `vulcan mdbase query --file q.yaml --output json`.
   Top-level names are effective values, `raw.*` is persisted frontmatter, `present.raw.*` /
   `present.record.*` test existence, and `this` is the optional context record.
5. Prefer existing saved views: `vulcan mdbase views --output json`, then
   `vulcan mdbase view <source> <view-id> --output json` (`--context <record>` when the view reads
   `this`). Obsidian `.base` sources selected by `x-obsidian.bases.include` appear there too.
6. To change fields of one record, read its revision with `mdbase read <path> --metadata`, then run
   `vulcan mdbase patch <path> --if-revision <revision> --set key=value --unset key --output json`
   (values are YAML: `priority=3`, `tags=[a, b]`). Only the named persisted fields change; the body,
   comments, and other keys stay as they are, and the report gives the new revision. For body edits
   use the normal note commands, which route collection records through the same validated,
   journaled pipeline. Edit saved views with
   `vulcan mdbase view-source read|update` and `--if-revision`.

7. Worldbuilding collections (a `_worldbuilding/pack.yaml` beside `_types/`, the worldbuilding
   model's type pack) have a stricter verdict than `mdbase validate`: run
   `vulcan wb check [path] --output json` after editing their notes. It first checks the
   frontmatter's structure: at most 32 levels deep (`shape.tooDeep`), no `__proto__` key
   (`shape.protoKey`; either makes it the note's only diagnostic), no integer-like key such as
   `"2"` at any depth (`shape.integerKey`), and no map mixing reference keys such as `$id` and
   `$note` (`shape.mixedReference`). Fix these before publishing: a sync refuses such a note. It
   then drops `null` keys, runs the
   type schema, then the model's rules (required keys, link target types, audience and overlay
   rules, duplicate ids and names, and time: the timeline each value resolves on, era, branch and
   continuity codes, `from` after `to`, overlapping track items, stale `sort_derived`; space:
   frames and bounds of coordinates, `within` and embedding cycles; the two sides of a relation,
   functional relations, ties between SL notes), with codes
   such as `audience.linkRule` or `time.fromAfterTo` and `item` paths like
   `placements[1].within`. An event without `span.to` lasts only its start's unit (a day, a year):
   write `to: {kind: open}` for one that is still going on. Notes under the pack's `excluded_paths` (`_worldbuilding/pack.yaml`; by
   default the story folders `Stories/`, `Worlds/*/Stories/`, `LoreVault/`, the legacy archives
   and `_templates/`) are outside the collection and never checked; a
   `rating/explicit` note is outside too, and gets only `audience.explicitTagged` if it also has
   an audience tag. Exit code 2 means errors; drafts (`canon: idea`) only warn about
   missing data. Over MCP the same check is the `wb_check` tool, listed only in worldbuilding collections: pass `path` for one note,
   `severity: "error"` or a code family such as `code: "time"` to narrow the list, and follow
   `page.next_cursor`; `errors` and `warnings` always count every diagnostic.
   `wb check` also lints player bases (`.base` files whose filters require
   `file.hasTag("audience/players")`): `history.playerBase` at `formulas.<name>` or
   `views[i].filters` when a formula or filter names a note players cannot see or reads
   `file.backlinks`/`file.inlinks`; pass the `.base` path to check one.
   `wb check --since <rev>` (e.g. `HEAD~5`) adds the history codes over the commits after `rev`:
   `history.canonRaised` and `history.uncited` for agent writes (commits whose
   `Vulcan-MCP-Profile` trailer names a profile with `agent = true`) that raise `canon` or add
   items to `personal`/`table` notes without `cites`, and `history.frozenCode` for codes changed
   after a note reached table canon. As an agent, write to `canon: idea` notes and cite your
   sources; these warnings are for the GM to review.
   `time.staleSortDerived` (and a missing `sort_derived` on `era` and `relative` values) is fixed
   by `vulcan wb refresh [path] [--dry-run]`, never by hand: it writes each value's resolved core,
   rewriting only the top-level keys that hold one. Vulcan's own writes (`note set`, `note patch`,
   MCP edits) already refresh the notes they write when the profile reads the whole collection;
   run it after editing a note other notes' relative dates point at, since those dependants are
   not rewritten. It refuses under a profile that cannot read every GM note.
8. To answer a question about a worldbuilding entity with its reasons, use
   `vulcan wb explain <note> --at <time> [--op exists|value|position|shape] [--field status]
   [--frame <frame or map>]
   [--branch <code>] [--players] --output json`. `--at` takes text in the timeline's notation
   (`"500 n. A."`), a number on its axis, or a JSON time value; an SL note stands for its subject.
   The default is the GM's view (SL notes applied); `--players` answers as players see it: only
   player-visible notes count (no SL notes, GM-only timelines, places or correlations), and a
   reference to a note players cannot see reads `#unresolved`, so check it before telling players
   anything. A permission
   profile that cannot read every GM note (tagged `audience/gm`) gets the players' view by default;
   `view.audience` in the result says which view answered. The result has
   the `answer`, the `sources` it comes from, `claims` beside it, `suggestions` from notes the view
   does not apply, `warnings` and a `trace` of every item considered. Answer from it instead of
   reading the notes' dates yourself: it applies margins, eras, branches and timeline conversions,
   and orders notes without dates by their chains of relative values (session 2 after session 1).
   Where branches differ the answer is `by_branch`, one answer per line; `--branch` asks one line,
   for `value` as for `exists` and `position`. Containers, anchors and referenced notes count as
   the view sees them: in the GM's view with their SL notes, and a prepared one as missing.
   `--op shape --frame <note>` answers a location's outlines and lines (`geometry`) in that frame,
   converted from embedded frames, with each item's `key` and `source`; an item in another frame
   shows as `other_frame` in the trace.
   Without `--output json` it prints the answer, sources and trace with the pack's labels
   (`_worldbuilding/labels.yaml`) in the universe's `content_lang`; `--lang en` picks another
   language. Parse the JSON, whose codes never change, rather than that text.
   A prepared or triggered note (`gm_status`) is hidden as not yet fact; add `--prepared` to ask
   how the plan would play out (GM's view only, marked `prepared` in `assemble`).
   Over MCP it is the `wb_explain` tool (listed like `wb_check`): `note` and `at` (text, a number
   or a time value object), optional `op`, `field`, `frame`, `branch`, `canon_floor`, `prepared`
   and `audience`. Left
   out, `audience` is the GM's view when the profile can read every GM note, else the players';
   pass `audience: "players"` before writing anything players will read.
9. For a table of worldbuilding entities at one time, run
   `vulcan bases eval <file.base> --timeline <timeline note> [--at <time>] [--players] --output json`.
   Each model-note row gets `wb`: `exists` (the full exists answer), `position` (the main track,
   plus `within_chain`, outermost last, when it is a single value), `span` (resolved bounds and
   their timeline), `sort` (the span start on the reference timeline, `null` when no correlation
   connects them) and `values` (the temporal fields the view shows, after SL notes). `--at`
   defaults to the timeline's `present`; `report.wb` says which timeline, time and view answered.
   In the players' view only player-visible notes (tagged `audience/players`, no SL form, canon
   `personal` or `table`, `gm_status` neither `prepared` nor `triggered`) and the files they
   reference become rows. Prefer it to Bases
   formulas for positions at a time, `within` chains and order across timelines.

## Guardrails

- Do not hand-edit record files to get around a validation error; fix the data or the type. A
  rejected write changed nothing.
- Never write fields whose schema entry says `editable: false`: lifecycle policies generate them
  or the schema marks them read-only. Read the record after a write to see generated values.
- Missing, `null`, empty, and defaulted values are different. A read default appears in effective
  values but does not satisfy a persisted `required` rule; do not persist a default just to make
  it visible.
- `stale_state` or `concurrent_modification` means the data changed underneath you: re-read and
  rebuild the change instead of retrying blindly or forcing it.
- `permission_denied` for mdbase controls means the profile cannot read `mdbase.yaml` or a type or
  contract file. Ask for an authorized profile; do not widen permissions yourself.
- Records you cannot read behave as if they do not exist (`view_not_found`, `context_not_found`,
  absent from results and diagnostics). Do not try to infer them from failures.
- An interrupted write is finished or rolled back automatically by the next CLI command, MCP tool
  call, or daemon request whose profile can read and write every file it touched (the CLI prints
  a stderr note naming the transaction). Until
  then it blocks reads and writes of the collection, and the error names the transaction. Do not
  widen permissions to clear it.
- A write is *blocked* when a file it touched changed since. A blocked write holds just its own
  files, records, `mdbase.yaml`, types, or contracts alike: everything else reads and writes
  normally against the files on disk, writes to its files fail with `recovery_blocked`, and every
  command warns about it. Run `vulcan repair mdbase-write status` to see the
  files, and use `accept-current` only when the user confirms the on-disk state is right.
- `now` stamps and `today()` use `settings.timezone`, or the device's timezone when it is unset.
  Suggest setting it only when devices in different timezones share the collection.
- CEL is not Dataview or the native query DSL; do not mix their syntax. Integral numbers are CEL
  `int`, strings use double or single quotes, and `&&`/`||` combine conditions.

## Example Moves

- "Which open tasks are overdue?" Read `mdbase schema task`, then query
  `types: [task]`, `where: 'status == "open" && present.record.due && due < today()'`.
- "Show the project's task board." `mdbase views`, then `mdbase view task.views project-open
  --context projects/alpha.md`.
- "Rename the saved view." `mdbase view-source read views/tasks.md`, edit the document, then
  `mdbase view-source update views/tasks.md --file doc.md --if-revision <revision>`.
