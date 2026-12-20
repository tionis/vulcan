# mdbase Collections

A directory with an `mdbase.yaml` file is an mdbase collection: ordinary Markdown records whose
frontmatter is described by portable type files, validated by JSON Schema, and queried with CEL.
Vulcan implements the mdbase v0.3 specification pinned at upstream commit `68b9a979`, and keeps
the files canonical: the cache under `.vulcan/` is derived and rebuildable.

Vulcan stays an Obsidian-compatible vault tool at the same time. Notes outside a collection, and
every ordinary command, behave exactly as before. mdbase semantics apply only to the explicit
`vulcan mdbase ...` commands and to writes that land on collection records.

## Layout

```text
mdbase.yaml            spec_version: "0.3.0", settings, optional x-* extensions
_types/task.md         kind: mdbase.type (name, match rules, schema, collection rules, lifecycle)
_contracts/...         kind: mdbase.contract (portable data contracts)
tasks/write-docs.md    a record: frontmatter + body
views/tasks.md         a saved-view record (type: view)
```

`settings.types_folder`, `settings.contracts_folder`, `settings.exclude`, record extensions, the
type key, the validation level, and the collection timezone are configured in `mdbase.yaml`.
The timezone (`settings.timezone`, an IANA name such as `Europe/Berlin`) sets `today()` and
lifecycle `today`, and lifecycle `now` stamps are written in it with a numeric offset
(`2026-11-02T19:40:12.345+01:00`), or with `Z` under UTC. Without it, Vulcan uses the device's
timezone (`TZ` when it names an IANA zone, else the system setting, else UTC), so stamps match
what TaskNotes and Obsidian write on that device. Set it when devices in different timezones share
the collection and must agree on `today()`.
Keys starting with `x-` are extensions and never produce unknown-key warnings.

## Reading

| Command | Purpose |
| --- | --- |
| `vulcan mdbase status` | Collection discovery, record/type/contract counts, registry health |
| `vulcan mdbase types` / `contracts` | Type and contract definitions with source revisions |
| `vulcan mdbase schema TYPE...` | Effective schema of one type composition (see below) |
| `vulcan mdbase validate [PATH]` | Validation diagnostics for every readable record, or one |
| `vulcan mdbase read PATH [--metadata\|--source]` | One complete record; `--metadata` skips body, links, and tags |
| `vulcan mdbase query QUERY` / `--file` | A canonical mdbase query (YAML or JSON) |

All of them accept `--output json` and return canonical mdbase envelopes. None of them changes the
collection; an initialized vault may update its rebuildable cache.

### Queries

```yaml
types: [task]
where: 'status != "done" && priority >= 2'
projections:
  overdue: { expr: 'present.record.due && due < today()' }
select: [title, status, projection.overdue]
order_by: [{ field: priority, direction: desc }]
limit: 20
```

Top-level names are effective values (read defaults applied); `raw.*` is the persisted frontmatter,
`present.raw.*` and `present.record.*` say whether a field exists, `file.*` is file metadata, and
`this` is the optional invocation context (`context: { this: { path: projects/alpha.md } }`).
Integral numbers are CEL `int`, so `priority * 2` works. Simple shapes (type selection, `&&` of
field comparisons and `startsWith` against literals, field selections, ordering, limits) run from
the index without loading bodies.

### Effective schemas

`vulcan mdbase schema task tracked` describes a record matched by both types: each type's source
and `schema_revision`, and every field with its declaring types, whether persisted frontmatter
requires it (a read default does not satisfy that), its read default, the lifecycle events that
generate it, and whether it is `editable`. A non-empty `conflicts` list means that composition
cannot be written until the type files agree; `required_features` names what a client must
support (`vulcan.lifecycle.v1`, `links`, `cel`, `cel_match`).

### Links

A type's `collection.links` declares which frontmatter fields hold links, by field selector
(`parent`, `related[]`, `placements[].map`):

```yaml
collection:
  links:
    relations[].target: {target_type: [npc, faction], validate_exists: true}
    placements[].map: {target_type: map}
```

`target_type` is one type name, a list of them (the target must match one), or `any`; type-file
validation refuses anything else. Link diagnostics (`link_not_found`,
`link_target_type_mismatch`, `link_invalid`) name the occurrence that failed, list positions
included: `placements[1].map`, `related[2]`.

Wikilinks and Markdown links resolve as Obsidian resolves them, so both tools agree on the
target: an authored ID for a bare `[[name]]` first, then `./` and `../` relative to the linking
note, then the exact path from the collection root (`[[Maps/X]]` is `Maps/X.md`, not a path below
the linking note's folder; a leading `/` allows nothing else), then the shortest matching path,
preferring notes under the linking note's folder. When a basename or path suffix matches more
than one note, the link still resolves that way and a `link_ambiguous_basename` warning lists
every candidate. Unlike Obsidian, matching is case-sensitive. Bare paths without link syntax
(`parent: ../tasks/parent.md`) stay relative to the linking note.

## Saved views

A record matched by the `view` type stores a shared query fragment and named views:

```yaml
---
type: view
id: task.views
version: 1
name: Task views
query:
  types: [task]
  where: 'status != "archived"'
views:
  - id: open
    name: Open tasks
    where: 'status == "open"'
    select: [title, priority]
    order_by: [{ field: priority, direction: desc }]
    presentation: { type: tasknotes.task-list }
---
```

- `vulcan mdbase views` lists every visible source with its revision and named-view properties.
- `vulcan mdbase view SOURCE VIEW` runs one; `SOURCE` is the record path or its `id`. Shared and
  named `where` combine with AND, projections merge, and a named `context` replaces the shared one.
- `context.this.on_missing` decides what `this` is without `--context`: `view` (the view record,
  default), `null`, or `error` (`context_required`). `--context PATH` always wins and must match the
  declared context `types` (`context_type_mismatch`); `--no-context` binds null.
- `--limit`, `--offset`, and `--timezone` override only this run. Presentation is advisory: every
  view runs headlessly, and rendered output is reported `unsupported_presentation`.
- `vulcan mdbase view-source read|create|update|delete` exchanges complete documents. Invalid
  documents fail with `invalid_view` before anything is written, `create` never replaces a file
  (`path_conflict`), and `update`/`delete` take `--if-revision` (`concurrent_modification`).

### Obsidian bases

```yaml
x-obsidian:
  bases:
    include: ['TaskNotes/Views/**/*.base']
```

Selected `.base` files are listed as `obsidian.base` sources (the path is the source ID; view IDs
derive from view names, `Open Work` → `open-work`, repeats get `-2`). They run with Vulcan's Bases
evaluator, not CEL, and stay authoritative: nothing is converted. An explicit `--context` is not
supported for bases yet (`unsupported_context`).

## Writing

To change fields of one record, patch its persisted frontmatter against the revision you read:

```sh
rev=$(vulcan --output json mdbase read tasks/a.md --metadata | jq -r .result.revision)
vulcan mdbase patch tasks/a.md --if-revision "$rev" --set status=done --set priority=2 --unset blocked
```

Only the named fields change; the body, comments, and other keys keep their bytes. A changed record
fails with `concurrent_modification`, a hidden or ungoverned path with `record_not_found`, and the
JSON report carries the persisted revision, including any lifecycle-generated values. Effective
defaults are never written back unless you set them explicitly.

Collection records are written through one validated pipeline: `note set`, `note patch`,
`note append`, `note create`, property `update`/`unset`, moves and renames, the refactor commands
(`rename-property`, `merge-tags`, `rename-alias`, `rename-heading`, `rename-block-ref`, `rewrite`,
`link-mentions`, `refactor split`, `refactor folder-notes`), Kanban card edits, property edits in
`bases tui`, language-server edits to closed notes, `web fetch --save`, Telegram bot captures,
attachments and `/undo`, scripts, and `view-source` all plan the complete change, check permissions
and uniqueness across everything they affect, apply lifecycle policies, journal the batch, and
replace files atomically. When a change also touches ordinary notes (a refactor's rewritten links),
they join the same transaction. A failure leaves no partial write. The next CLI command finishes
or rolls back an interrupted write on its own when its permission profile can read and write every
file the write touched; `repair` commands do not, so they show the transaction as found. Long-running hosts do the same before each request under
their own profile: MCP tool calls, the language server, `vulcan serve`, and the daemon's REST API
and per-vault routes. `vulcan repair mdbase-write status|recover|accept-current`
inspects and resolves one that needs a decision (a touched file changed since) or a broader profile.
A write that needs a decision blocks only its own files while it waits, records or controls alike:
the rest of the collection reads and writes against the files as they are on disk, and every
command warns about it until it is resolved.

`edit --new` and new notes from `browse` create an empty record the same way before the editor
opens it; what the external editor saves afterwards is its own write.

Outline pull and the artifact, TextBundle, and wiki-package imports publish their own plans and do
not write records: when one would create or change a record they stop before writing anything with
`mdbase_collection`. Pull or import into a folder outside the collection, or add that folder to
`settings.exclude` in `mdbase.yaml`.

A write is refused only for problems it introduces. If a record already fails validation, for
example an old malformed date, a write that changes some other field still succeeds and reports the
old problem as a warning; giving the broken field a different invalid value, or breaking another
field, is refused. Run `vulcan mdbase validate` to find such records before they surprise you.

## Permissions

Every mdbase command honors `--permissions PROFILE`. Reading anything requires read access to
`mdbase.yaml` and every type and contract file; without it commands fail with `permission_denied`
instead of applying a less restrictive schema. Records outside the read scope are absent: they are
not listed, not valid link or context targets, and do not appear in diagnostics, views, or change
listings. Writes need read and write access to every affected path.

## Hosts and change notifications

`vulcan serve` (and the daemon's vault host) exposes `GET /mdbase/query`, `/mdbase/read`,
`/mdbase/types`, `/mdbase/contracts`, `/mdbase/schema?type=`, `/mdbase/views`, and
`/mdbase/view?source=&view=`. With watching enabled, `GET /mdbase/changes?after=N` returns numbered
notifications (`controls_changed` and the changed paths) that are published only after the derived
cache reflects them; `reconcile: true` means older notifications were dropped and the client should
re-read what it shows. Without a watcher the route answers 501.

Loading a collection is passive: opening configuration, types, contracts, provider- or
workflow-shaped records, or views never runs lifecycle policies, plugins, or embedded scripts.

## Conformance and features

`vulcan mdbase conformance` runs the pinned upstream suites and Vulcan's native feature gates;
`--claim` emits a machine-readable claim only when every required case passes.

| Name | Kind | Since |
| --- | --- | --- |
| `core_read`, `collection_semantics` | upstream profile | MDB.4 |
| `cel`, `cel_match`, `cel_query`, `links` | upstream profile | MDB.5, MDB.6 |
| `view_records`, `writable_view_sources` | upstream optional feature | MDB.8 |
| `vulcan.record_write.v1`, `vulcan.lifecycle.v1` | Vulcan feature | MDB.7 |
| `vulcan.saved_views.v1` | Vulcan feature | MDB.8 |

Not claimed: upstream `core_write` and `lifecycle` (managed type packs are deferred) and
`obsidian_bases_views` (no oracle corpus captured from Obsidian exists yet).

### When a collection or feature is absent

- Without `mdbase.yaml`, `vulcan mdbase ...` commands fail with `not an mdbase collection: missing
  mdbase.yaml`, and every other command treats the files as ordinary notes.
- A feature that is not claimed is simply not offered: for example, base views reject an explicit
  context, and rendered view output is unsupported. Nothing silently approximates it.

### Upgrade notes

- The specification revision is pinned. Upgrading it is an explicit, reviewed change of the bundled
  schemas and suites; claims name the pinned commit in `x-vulcan-upstream-commit`.
- Type definitions now report `revision` and `schema_revision`, and contracts report `revision`;
  clients that compare whole definitions should expect these members.
- `x-*` keys in `mdbase.yaml` no longer produce `unknown_config_key` warnings.
- Integral frontmatter numbers bind as CEL `int` instead of `uint`; arithmetic such as
  `priority * 2` that previously failed now evaluates.
- `this` in queries now uses the context record's own schema fields, so `this.missing == null` and
  `this.present.raw.*` evaluate instead of failing when the candidate's type lacks those fields.
