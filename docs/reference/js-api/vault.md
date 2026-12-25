`vault` is the primary JS entrypoint for interacting with indexed vault state.

Available today:

- `vault.note(pathOrName)` to resolve one note.
- `vault.notes(source?)` to iterate or filter note collections.
- `vault.query(dsl, opts?)` to execute structured queries, or `vault.query()` to build one fluently.
- `vault.search(query, opts?)` to run content-oriented search, or `vault.search()` to build one fluently.
- `vault.diffText(before, after, opts?)` to render a small unified diff.
- `vault.plan(opts?)` / `vault.mutation(opts?)` to collect dry-run/apply mutation plans.
- `vault.graph.shortestPath(from, to)`
- `vault.graph.hubs(opts?)`
- `vault.graph.components(opts?)`
- `vault.graph.deadEnds(opts?)`

- `vault.daily.today()`
- `vault.daily.path(date?)`
- `vault.daily.get(date)`
- `vault.daily.range(from, to)`
- `vault.events({ from, to })`
- `vault.set(path, content, opts?)`
- `vault.create(path, opts?)`, where `opts` is the content as a string or `{ content?, frontmatter? }`
- `vault.append(path, text, opts?)`
- `vault.patch(path, find, replace, opts?)`
- `vault.update(path, key, value)`
- `vault.unset(path, key)`
- `vault.transaction(fn)`
- `vault.withLock(paths, fn)` reserves the concurrency-friendly shape for mutation tools; today it runs the callback in-process.
- `vault.refactor.renameAlias(...)`, `renameHeading(...)`, `renameBlockRef(...)`, `renameProperty(...)`, `mergeTags(...)`, `move(...)`
  Each refactor commits on its own, so it cannot run inside `vault.transaction()`. Like `vulcan
  refactor`, a refactor or move that touches an mdbase collection record is one validated, journaled
  mdbase write together with the other notes it rewrites; a rejection leaves every file unchanged.
- `vault.inbox(text)`

Collection results use the shared DataArray pipeline, including `.where()`, `.sortBy()`, `.limit()`, and `.forEach()`.

Mutation plans are useful for custom tools:

```js
const plan = vault.plan({ dry_run: input.dry_run })
  .append("Daily.md", "- [ ] Review")
  .diff("Daily.md", before, after);

return plan.result();
```

Note objects expose `note.section(opts)`, `note.block(id)`, `note.patch(...)`,
`note.append(...)`, and `note.properties.get/set/unset/merge(...)` wrappers over
the same permission-checked vault APIs.

Calendars, task lists and contacts (the vault's calendar and contact sources: `webcal`, `caldav`
and `carddav` routes) are read through `vault.calendar` and `vault.contacts`:

- `vault.calendar.sources()`: the sources the profile may read, with each replica's refresh time.
- `vault.calendar.agenda({ from?, to?, zone?, sources? })`: the occurrences in a window (default
  today plus 7 days, at most 366, in the vault's reminder timezone), merged in time order, with the
  open tasks of task lists due in it under `tasks`, as `vulcan calendar agenda` reports them.
- `vault.calendar.events({ source?, from?, to?, query? })`: the occurrences of one source or all,
  optionally only those whose summary or location contains `query`, under `events`.
- `vault.calendar.event(source, uid, recurrenceId?)`: one event's master and overrides (or one
  override), with the notes bound to it, under `events`.
- `vault.calendar.free({ minutes?, from?, to?, zone?, dayStart?, dayEnd?, allDayBusy?, sources? })`:
  open slots of at least `minutes` (default 30), as `vulcan calendar free` finds them.
- `vault.calendar.tasks({ source?, status?, zone? })`: the tasks (`VTODO`) of task lists once per
  task, `status` being `open` (default), `done` or `all`, as `vulcan calendar tasks` lists them.
- `vault.calendar.materialize(source, uid, recurrenceId?, { path?, template? })`: create the note
  for an event or one occurrence, as `vulcan calendar meeting-note` does, bound to it with a
  `reference` binding and with attendees linked to person notes; `path` names the note and
  `template` applies a template. The vault holds one note per event or occurrence: once it exists
  (and is indexed), the call returns it with `created: false` instead of failing. It writes a note,
  so it needs `--sandbox fs` or higher, and it is not part of `vault.transaction()`.
- `vault.contacts.search(text, { source?, limit? })`: contacts whose name, nickname, organization
  or email contains `text`, or whose phone has its digits, under `contacts`.
- `vault.contacts.get(source, uid)`: one contact with its bound and matching person notes, under
  `contact` (`null` when there is none).
- `vault.contacts.forNote(note, { from?, to? })`: the contacts matching a person note by email,
  else name, and their events in a window (default 30 days), as the companion's person panel shows.

These read the device-local replicas only, never the network, so they work in the `strict` tier;
`vulcan calendar refresh` or the daemon keeps the replicas current. The permission profile's
`sources.read` scopes apply: a source it does not name is left out, and naming one explicitly
fails. Results carry `reproducible: false`, and reproducible (static) renders refuse them, since
they depend on this device's last refresh. DataviewJS gets the same functions as `dv.calendar` and
`dv.contacts`; called directly, `dv.calendar(opts)` returns the agenda's occurrences and
`dv.contacts(text)` the matching contacts as DataArrays:

```js
dv.table(["When", "What"], dv.calendar({ to: "2026-12-31" })
  .map((event) => [event.start.value, event.summary]));
```

DQL's `FROM` stays Dataview-compatible and has no calendar or contact sources; Bases has
`source: { type: calendar }` and `source: { type: contacts }`.

Write operations require `--sandbox fs` or higher. Web helpers live under the separate `web` namespace and require `--sandbox net` or higher.

See also: `help js`, `help js.vault.graph`, `help js.vault.note`.
