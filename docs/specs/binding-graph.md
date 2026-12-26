# Binding graph

Status: implemented (roadmap 15.2, 2026-12-26). Code: `vulcan-core/src/binding_graph.rs` (model,
cache table, cross-checks), `vulcan-app/src/binding_graph/` (projection builder, reports,
`doctor` findings), connector accessors `route_bindings` in each connector's `state.rs`.

The binding graph projects every relationship between a vault note and a remote object as a typed
edge, so queries, `vulcan graph bindings`, `vulcan doctor`, REST and MCP can find published,
imported, mirrored and referenced notes, and bindings that are stale, unbound, multiply bound or
conflicting. It is derived data: it never writes frontmatter and never adds markers to notes, and
it can be rebuilt at any time from the vault and the routes' durable state (design document §4.2,
`docs/guide/information-hub.md`).

## 1. Sources

An edge comes from one of three origins (`origin`):

| Origin | Read from | Example |
| --- | --- | --- |
| `frontmatter` | a `vulcan.bindings[]` entry (`vulcan_core::bindings`) | a meeting note's `reference` to a calendar event |
| `property` | a connector-native property read through its adapter | HedgeSync's `hedgedoc` property, one edge per HedgeDoc route that serves its server |
| `route_state` | a route's durable mappings (outside the cache) | Outline publish profiles and pull routes, SilverBullet and Git wiki routes, HedgeDoc routes, rpg-engine pulled and pushed pages |

Route-state relations follow the route: a `pull` route's mappings are imports, a `push` route's
publications, a `mirror` route's mirrors. Outline publish profiles are publications, named after
the one pushing Outline route that uses the profile, else after the profile. rpg-engine pulled pages
are imports and pushed notes publications, whatever the route's direction. Calendar and contact
sources keep no note mappings: notes reach them only through `reference` bindings.

## 2. Edges

| Relation | Edge |
| --- | --- |
| `publication` | `published_to` |
| `import` | `imported_from` |
| `mirror` | `mirrors` |
| `reference` | `references` |
| `proxy` | `proxies` |

Each edge carries:

- `path`: the note, or `null` for a remote object whose recorded note is gone;
- `edge`, `relation`, `route`, `connector` (absent when the route is not configured);
- `remote_id` as authored or recorded, and `remote_key`, the connector's comparison form (Outline
  and rpg-engine UUIDs fold ASCII case, SilverBullet and Git wiki paths compare in NFC, HedgeDoc
  URLs and iCalendar/vCard UIDs exactly); `remote_type` and `recurrence_id` when known;
- `source`: where an authored binding sits (`vulcan.bindings[2]`, or the property name);
- `authored`: the frontmatter value exactly as written, unknown keys included;
- `resolved`: what Vulcan resolved, never identity: a HedgeDoc note URL, a route's last agreed
  revision and title, and for an unbound object the `local_path` the route recorded;
- `issues`: the codes below.

The authored, parsed (`remote_id`, `relation`, ...) and resolved forms sit side by side; nothing
is normalized in place.

## 3. Issues

| Code | Found by | Meaning |
| --- | --- | --- |
| `malformed-binding` | parsing | an entry that cannot be read (it has no edge; doctor reports it) |
| `unknown-binding-key` | parsing | a key this version does not know, kept as authored |
| `duplicate-binding` | parsing, validation | a second binding of one note to the same object |
| `unknown-route` | validation | the route is not configured |
| `relation-not-allowed` | validation | the route cannot take the relation (reference sources take only `reference`) |
| `multiply-bound` | validation, cross-check | an exclusive object (any relation but `reference`) held by several notes |
| `stale-binding` | replicas, route state | the remote object is gone: an event or contact a refreshed source no longer has, an rpg-engine page trashed outside the route, an Outline document pending archive |
| `unbound-remote` | cross-check | a route still maps the object to a note that is not in the vault |
| `conflicting-binding` | cross-check | a note's authored binding and a route's state name different exclusive objects on one route |
| `pending-conflict` | route state | the route recorded a conflict it has not resolved |

Validation is `integration binding validate`'s: its diagnostics carry the same codes and the index
of the authored entry. The cross-check folds a route-state mapping into the authored binding of the
same note and object (the authored edge keeps its origin and gains the route's `resolved` data), so
a note bound in frontmatter and synced by its route has one edge.

## 4. Storage and freshness

The projection is stored in the cache table `binding_edges` (schema 47; one row per edge, the edge
as JSON plus lookup columns) with its computation time in `meta`. A rebuild clears it. It is
refreshed by `vulcan graph bindings` and `vulcan doctor`; ordinary scans do not rebuild it, because
it reads every route's state. REST and MCP build a projection per request without storing it, so
read-only surfaces never write the cache.

`file.bindings` (DQL, Bases expressions, `vulcan query`) lists a note's stored edges as objects,
for example `LIST WHERE any(map(file.bindings, (b) => b.edge = "published_to"))`. It reflects the
last refresh. Dataview page objects (`dv.page`, `TABLE file`) keep Dataview's shape and do not
include it; read it by name. Routed reads carry it.

## 5. Surfaces

- `vulcan graph bindings [ROUTE] [--note N] [--edge E] [--origin O] [--issue CODE] [--issues]`:
  JSON lines (one edge each) or text; `--edge` takes the edge or relation name.
- `vulcan doctor`, section `bindings`: every validation diagnostic, plus the issues of
  `property` and `route_state` edges (`unbound-remote`, `conflicting-binding`, `multiply-bound`
  across origins, `pending-conflict`, `stale-binding`), each once, and `route-state-unreadable` for
  a route whose state could not be read. HedgeDoc's own binding checks follow in the same section.
- `GET /{id}/graph/bindings` (`docs/specs/daemon-rest-api.md`): the same filters as query
  parameters; the body is `{summary, edges, route_errors}`.
- MCP `graph_bindings` (admin tool pack, read-only).

## 6. Permissions

Every surface limits edges to notes the caller may read. Under a restricted profile, remote objects
whose note is gone belong to no readable note and are left out, `multiply-bound` messages name only
readable holders, and route errors say which route failed but not why.

## 7. Not covered

Proxy notes for opaque remote objects (15.5) are left out until a connector needs them. Route
state stays connector-owned: the projection reads it through each connector's accessor and never
writes it.
