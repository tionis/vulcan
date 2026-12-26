# HedgeDoc connector

**Status:** Decided 2026-12-01; implemented 2026-12-02 (see "Implemented"). Roadmap 15.8 (HedgeDoc).
Vault sync with link and attachment translation is proposed below ("Vault sync", 2026-12-03).

Eric uses HedgeDoc heavily. Vulcan supports all four ways of working with it: publishing vault
notes to HedgeDoc, pulling HedgeDoc notes into a vault, two-way sync of individual notes, and live
editing sessions. The target is HedgeDoc 1.x (1.10.4 or newer, the first release on Socket.IO 4).
HedgeDoc 2 is out of scope until it ships a stable release.

## Decision: a shared Rust core, not a supervised CLI

Earlier roadmap text kept HedgeDoc transport out of Vulcan and planned to supervise the
`hedgesync` CLI. That is replaced. `hedgesync` (Eric's project, TypeScript, AGPL-3.0-only) is being
rewritten in Rust, and its protocol core becomes a library crate that both the new `hedgesync`
CLI and Vulcan depend on. Alternatives considered:

- **Supervising the `hedgesync` process** (its `bridge` JSON protocol, or a generic connector RPC).
  Every device running the daemon would need a compatible binary, and every route operation would
  cross a process boundary. A generic connector-process protocol remains a separate idea for a
  connector that cannot be linked as a crate; HedgeDoc should not define it.
- **A Vulcan-only Rust port.** Works, but duplicates the protocol in a place hedgesync cannot use.

Live sessions run in Vulcan's daemon, not in a child `hedgesync share` process. Vulcan must own
every write to the vault file: remote edits go through the vault write lock and Vulcan's writers
(routes, auto-commit, sync, indexing) know the session holds the note. Two programs writing one
file without knowing about each other is the failure this avoids.

## What Vulcan needs from the core crate

These are requirements for the crate's design, written for the rewrite. The crate is called
`hedgedoc` here; the name is the rewrite's choice.

1. **Licensing.** Vulcan is MIT OR Apache-2.0. The core crate must be under a license Vulcan can
   link without changing its own terms (MIT OR Apache-2.0 is simplest). The CLI may keep AGPL.
2. **A library with no CLI concerns.** No argument parsing, terminal output, process exit,
   global configuration, or implicit reads of `~/.config/hedgesync`. Credentials and server URLs
   come from the caller. Logging through `tracing` (or nothing), never stdout.
3. **Usable without an async runtime.** `vulcan-core` and `vulcan-app` are synchronous. Either a
   blocking API, or an async core with a blocking facade that does not require the caller to own a
   Tokio runtime. The daemon runs connector work on blocking threads.
4. **Toolchain and dependencies.** Builds on Rust 1.100 (Vulcan's pinned toolchain), edition 2021
   or later. Reuse the versions Vulcan already ships so the build does not carry two copies:
   `reqwest` 0.12 with `rustls-tls` and `blocking` (no OpenSSL), `tungstenite` 0.29, `rustls` 0.23,
   `serde_json` 1, `url` 2. Optional features for anything Vulcan does not need (MCP, terminal UI).
5. **One-shot operations over HTTP:** download a note's text; create a note with initial text,
   optional alias (FreeURL) and permission; list history entries with tags and pinned state;
   list and read revisions; read note metadata (title, tags, permission, owner, last change);
   change permission; delete; export. Resolve and normalize note URLs (alias, short ID, long ID)
   to one stable identity per server.
6. **A realtime session:** connect (Socket.IO 4 over websocket, session cookie), the current text
   and revision, submit local edits as text operations, receive remote edits with the text after
   each, wait until the server acknowledged every local edit, reconnect and catch up
   (`get_operations`, or a resync when the server cannot), presence optional. Cancellation from
   the caller: a session must stop promptly when Vulcan's daemon cancels the job.
7. **A conditional write.** Given the text Vulcan last synced (the base) and the new local text,
   apply the difference base → local as one operation against the current revision, so edits
   others made since are kept, and report whether the result equals the local text or merged
   others' changes. Also a strict form: write only if the note's current text still equals the
   base, otherwise report a conflict without changing anything. Never a blind replace for routes.
8. **Typed errors** Vulcan can map to its connector-neutral codes (`docs/guide/information-hub.md`,
   `RemoteErrorKind`): unauthorized (no or expired session), forbidden (no edit permission,
   including HedgeDoc's silent drop of edits, detected by the missing acknowledgment), not found,
   incompatible server (Socket.IO 2, HedgeDoc 1.10.3 or older), rate limited, unavailable,
   protocol (unexpected messages, OT desync), transport, timeout. Messages never contain cookies.
9. **Limits:** timeouts on connect, acknowledgment, and HTTP; a maximum note size the caller sets.
10. **Text offsets in UTF-16 code units on the wire, Rust strings at the API.** Callers never see
    UTF-16 positions.
11. **Session cookie store** in a documented format the new CLI writes and Vulcan can read
    read-only, so one `hedgesync login` serves both. The cookie is a device-local secret, never in
    a vault.
12. **A test server** (the Socket.IO stand-in hedgesync's end-to-end tests use) behind a feature
    or in a companion crate, so Vulcan's route and live-session tests run offline against the
    same reference behavior.

Pin the crate by Git revision until it is published.

## Vulcan side

### Bindings

HedgeSync's convention is the binding format: a `hedgedoc` frontmatter property (name
configurable) holding a full note URL, a note ID plus the profile's default server, or an object
with `url`/`href`/`link` or `noteId`/`id` plus optional `serverUrl`/`server`. Vulcan reads all
forms, writes the full-URL form for new bindings, and keeps existing values as they are
(roadmap 15.x: binding `show` and the HedgeSync `migrate` adapter).

Only the text below the frontmatter syncs; the frontmatter stays local, as in HedgeSync. HedgeDoc's
own YAML block (title, tags, `type: slide`) is part of that body text.

### Connector

A `hedgedoc` connector descriptor (`vulcan-app/src/integrations/connectors.rs`) in a new
per-note family: a route selects bound notes (all notes with the property, or a folder or query)
instead of a remote tree. Route modes as for folder connectors: pull (remote or review authority),
push (local or review), mirror (review: conflicts stop the run). Durable per-route state outside
the cache records, per note, the remote identity, the last synced body hash, and the base text the
conditional write needs. The removal guard, budgets, locks, dry runs, and error codes are the
shared route ones.

Pulling notes in (not yet bound) uses the history listing, optionally filtered by tag, and creates
bound notes in a route's folder.

### Live sessions

`vulcan hedgedoc share <note>` (and a daemon job to start, stop, and list sessions) holds a
realtime session for one bound note:

- a save of the vault file becomes one operation from the last synced text;
- a remote edit is written to the file only while the file still matches what Vulcan last wrote;
  otherwise local and remote changes are merged first, keeping both;
- writes go through the vault write lock; the note's routes skip it while the session runs and say
  why; auto-commit and indexing see ordinary writes;
- a dropped connection reconnects and catches up; a session that cannot (permission revoked, note
  deleted) stops and reports.

## Decided with the rewrite (2026-12-01)

- The core crate is `hedgesync-core`, in a Cargo workspace in the hedgesync repository with the
  CLI and a test-server crate. The core is to be MIT OR Apache-2.0 (Eric owns both projects).
- The leading design is a sans-IO core (protocol state machine, OT, conditional merge, URL
  identity) with a blocking reqwest/tungstenite layer for Rust and a WASM build for the Obsidian
  plugin. Vulcan asked for: no clocks or randomness in the core (the caller passes time in),
  conditional merge as a pure function, a blocking `next_event(deadline)` session API with a
  cancel handle, and an in-process test server that can inject concurrent edits, dropped acks,
  and disconnects.
- Reviewed (hedgesync 929d42d, not yet pushed): `Session`/`LiveSession` with `next_event(deadline)`
  and a cross-thread `CancelHandle` (also for `Client::open_with`), `ErrorKind` mapping one-to-one
  onto Vulcan's remote codes, and a stopped session that keeps reporting the error that stopped
  it. Conditional writes are `merge::merge_with(base, local, current, Granularity)` and
  `replace_if_unchanged`. The merged text never depends on the granularity; only the reported
  `conflicts` (byte ranges of the base) do. Routes use `Granularity::Line` and stop on any
  conflict under review authority, like Git and the Outline pull's diff3 conflicts: two edits
  sharing a line conflict, edits on adjacent lines merge. Live sessions merge at character level.

## Implemented (2026-12-01)

Bound-note routes, pinned to `hedgesync-core` a848222 (`vulcan-app/src/hedgedoc/`): the
connector descriptor, `[integrations.hedgedoc.profiles]` (`server_url`, `cookie_env`,
`cookie_store`, `property`, `query`, `permissions`, `timeout_seconds`), and pull, push, and
reviewed mirror routes as described under "Connector", with the route state in
`integrations/hedgedoc/<route>.json` recording per HedgeDoc note URL the vault path, the note's
identity (published name and creation time), and the agreed base. Pulling unbound notes in from the
history (`import_history`, `import_tags`) and `vulcan hedgedoc create|open` followed on
2026-12-02, as did `integration binding show` and the doctor's `bindings` section,
`integration binding migrate`, routes reading `vulcan.bindings` entries, and live sessions in the
foreground (`vulcan hedgedoc share|sessions|stop`, `vulcan-app/src/hedgedoc/live.rs`), and daemon
jobs that start, list, and stop them (`vulcan hedgedoc share --daemon`, REST
`/{id}/integrations/hedgedoc/sessions`, `vulcan-daemon/src/rest_hedgedoc.rs`). Daemon sessions run
under the registration's permission profile, end when the daemon shuts down (after flushing,
before the final synchronization), and are not restarted with it. Sessions on open buffers in
editors followed the same day: `vulcan lsp` holds one on each open note bound to a HedgeDoc note a
profile serves, syncing the buffer rather than the file (`docs/specs/editor-integration.md`, "Live
sessions"), through the connector-neutral `vulcan_app::integrations::live` interface that the file
sessions above also run on.

How live sessions are built: a session claims its note with an OS lock under the vault's
operational state (`integrations/sessions/<hash>.lock`, shared by every connector, released when the process ends,
even after a crash) beside a JSON record of who holds it; routes probe the lock and skip held
notes, `sessions` lists records whose locks are held (removing stale ones), and `stop` leaves a
stop request the session polls every 200 ms, so it works wherever the session runs; a stopping
session first sends a save it has not taken up yet, then waits for its edits to be acknowledged. Starting
reconciles the two sides: equal texts or one empty side need nothing more, different texts merge
from the route's base (given a route whose state has synced this note at this path), and different
texts without a base are a `conflict`. Remote events write the remote text under the vault write
lock when the file still holds the last synced body, otherwise they merge the file's body into the
session first (`LiveSession::merge(last, body)`); a changed file hash on a tick submits the body the
same way. Writes are atomic replacements; the index is refreshed incrementally at most every 2
seconds and when the session ends. Stopping flushes pending operations for up to 5 seconds. When
a session starts and when it ends (an editor session: at the start and after each save, when the
file holds what HedgeDoc has), it records that text as the base of every HedgeDoc route whose
state maps the note to this path, under the route lock, so a route's next run compares later
changes on either side against what the session left both holding. An editor buffer closed without
saving therefore leaves only HedgeDoc changed, and the route pulls it rather than pushing the
older file back.

A conformance run against a real HedgeDoc 1 server, `vulcan-cli/tests/hedgedoc_conformance.rs`,
runs when `VULCAN_HEDGEDOC_CONFORMANCE` holds the URL of a server that lets guests create and
edit notes: it creates a note through `POST /new`, pulls it into a mirror route, pushes vault
edits through the realtime protocol (checked through `GET /<id>/download`), merges edits from a
second vault on other lines, and stops on edits to the same line without writing.
`scripts/hedgedoc-conformance.sh` starts a pinned, checksum-verified release tarball with SQLite
and runs it; the `hedgedoc-conformance` CI job does so for 1.10.4, the oldest release supported,
and 1.12.3 (2026-12-25).

## Decisions

- Live sessions start automatically only in an editor (decided 2026-12-02): opening a note bound to
  a HedgeDoc note a profile serves starts one on its buffer, unless `editor.live_sessions = false`
  or the client turns it off. The editor holds the only copy being written, so syncing its buffer
  needs no guessing; a session that wrote the file under an open buffer would. Sessions on files
  (`vulcan hedgedoc share`, `--daemon`, REST) stay on request: starting one for every bound note
  would hold hundreds of connections and keep routes off those notes for nothing.
- A note bound in Obsidian to a server no Vulcan profile serves is skipped by routes (decided
  2026-12-02). Without a profile Vulcan has no credentials for that server, and following URLs found
  in synced frontmatter would let anyone whose notes reach the vault make the device contact a host
  of their choosing. `vulcan doctor` lists such bindings under `bindings` and names the profile to
  add; `integration binding show` shows them meanwhile.

## Vault sync: links, attachments, metadata

**Status:** Proposed 2026-12-03, agreed in outline with Eric. Link translation (`links =
"translate"`) and the session refusal are implemented (2026-12-03), and so are `create_unbound`,
the run order, managed metadata, translating live sessions and attachments (2026-12-04). Extends the
bound-note routes above from syncing note bodies verbatim to syncing a vault folder with
HedgeDoc in both directions. Links between notes and to attachments are rewritten to their
counterparts on each side, attachments travel along, and titles and tags are kept right on the
HedgeDoc side.

Notes are written on both sides. Notes and links that start in HedgeDoc must arrive in the vault
as ordinary vault notes and links. They must not only survive a round trip of vault text.

### Scope and the order of a run

A route still selects bound notes by folder or query. Three additions make a folder a whole
synced space:

- `create_unbound = true` (push and mirror routes): every note in the route's selection that no
  binding names gets a HedgeDoc note, created with `create_permission` (default `private`). The
  binding is written as `vulcan hedgedoc create` writes it.
- `import_history` (existing) brings notes that start in HedgeDoc into the route's folder.
- Links are translated (below), so every note must have its counterpart before any body is
  written.

A run therefore goes in a fixed order:

1. Plan, under the route lock: list what to import, create, pull and push. Dry runs stop here.
2. Import history notes no binding names (existing behavior).
3. Create remote notes for unbound vault notes. Their initial text is the rendered body, with
   links to notes that don't have a counterpart yet rendered as plain labels. The state records
   each pair as soon as HedgeDoc answers, so an interrupted run adopts it on retry.
4. Every note now has its counterpart: translate and pull or push each note.

Notes outside the route are never created remotely as a side effect of being linked to. That
would publish notes nobody chose to share.

As implemented (2026-12-04): `create_unbound` and `create_permission` sit on the HedgeDoc profile
beside `import_history`. Validation requires a push or mirror route and a `local_root` or profile
`query`, so the whole vault is never published by default. With `create_unbound` the route's
candidates are every note of its selection, not only those setting the property. When a plan
has imports or creations and no conflict, they are carried out first. Then the bound notes are
planned afresh against an updated index, so links to the new notes render in the same run, and
the report merges both passes. A created note is saved in route state before its binding is
written. An unbound note the state still records is bound again (a `create` action naming the
existing URL), not created twice. As a result, a binding removed by hand comes back while the
note stays in the selection.

### Two forms of one body

With translation on (`links = "translate"` on the route's HedgeDoc profile, beside
`import_history`, since route settings are shared by every connector; `"verbatim"` is today's
behavior and stays the default), a body has two forms:

- **The vault form** is the body as written in the vault. It is canonical.
- **The remote form** is the body rendered for HedgeDoc: `render(vault body, mappings)`.

`render` returns the remote text and a *span map*: for every rendered link, its range in the
vault form and its range in the remote form. The route state keeps, per note:

- the vault base: the vault form both sides last agreed on;
- the remote base: the remote form HedgeDoc held at that moment;
- the span map between the two bases;
- remote-only metadata (see "Metadata").

All of it stays in route state, never in note content or frontmatter.

Decisions are taken in vault terms: the remote text is first translated into vault form
(below), and the route compares and merges vault forms as it does without translation.

**Push:** render the vault body and write it conditionally on the remote text the run read, as
today. A note whose vault form is unchanged but whose remote text is not its current rendering
(a link target gained its HedgeDoc note, or the route just started translating) is pushed too,
by routes that push.

**Pull:** translate the remote changes into vault terms, then merge as today:

1. Diff the remote base against the current remote text.
2. Map each changed range into the vault base through the span map:
   - A change entirely outside rendered links shifts by the offsets of the spans before it, and
     its new text is unrendered (below).
   - A change that touches a rendered link is widened to the whole span or spans it touches. Its
     replacement is the unrendered new remote text of the widened range.
3. Applying the mapped changes to the vault base gives the remote text in vault form. Then
   `merge_with(vault base, vault body, remote in vault form)` decides, as today.

This round-trips: a link nobody touched in HedgeDoc comes back exactly as written, whether it was
a wikilink, an alias, an embed, a block reference or a plain-label fallback. Only text someone
actually changed in HedgeDoc goes through the default unrendering. Property test: for any body
and mapping, pulling an unchanged remote gives the body back unchanged, and a remote edit outside
links gives exactly that edit in the vault.

**Mirror:** pull as above, then push the merged result.

When the remote text both sides agree on is not the rendering of the vault base (a pull-only
route, or HedgeDoc kept a label of its own), the span map records the whole lines where the two
differ instead. A later change on those lines is unrendered as HedgeDoc has it; changes elsewhere
map as above. No span is empty on HedgeDoc's side: `hedgesync-core` could not keep its vault text
when a neighbouring line changes.

### Rendering

`render` uses Vulcan's resolved links: the cache stores raw and resolved forms, so no second
resolver is needed.

| In the vault | In HedgeDoc |
|---|---|
| link (wikilink or Markdown) to a note bound to this server | `[label](note URL)`; label from the alias, else the note's title |
| `[[Note#Heading]]` | note URL with `#anchor`, using HedgeDoc 1's own heading-id rules |
| `[[Note#^block]]` | link to the note without an anchor (HedgeDoc has no block ids) |
| `![[Note]]` (note embed) | an ordinary link (HedgeDoc has no transclusion) |
| link to a heading in the same note | `#anchor` |
| link to a note with no counterpart (outside the route, or not yet created) | its label as plain text; a diagnostic names it |
| image or attachment embed | see "Attachments" |
| `^block` markers at line ends | left visible, so editing that line in HedgeDoc can't lose them |
| external URLs, code spans and blocks | untouched |

A link to a note that a different route binds to the same server renders as that note's URL, like
the Outline publication's links to documents another route pulled. Unresolved and ambiguous links
render as plain labels and are reported, never guessed.

### Unrendering

These defaults apply only to remote text that changed (see "Pull"):

- A link to the URL of a note bound in the vault becomes a link to that note, in the vault's style
  for new links (the setting move and rename rewriting already use). A `#anchor` that matches a
  heading of the target under HedgeDoc's rules becomes a heading link; otherwise the link points
  at the note and a diagnostic names the anchor.
- A link to a note in the account's history that isn't in the vault yet: with `import_history` on,
  step 2 of the run imported it, so it resolves. Otherwise it stays a URL.
- An upload URL of this server becomes a local embed (see "Attachments").
- Any other URL stays a URL.

### Metadata

`remote_metadata = "managed"` (the default stays `"body"`, today's behavior: HedgeDoc's YAML block
is part of the body) gives HedgeDoc a generated YAML block and keeps it out of the vault body:

- **On push**, the remote block holds:
  - `title`: from the note's name, unless the body begins with a level-1 heading (HedgeDoc then
    takes that);
  - `tags`: from the note's `tags` property;
  - every remote-only key the state holds (`type: slide`, `breaks`, `GA`, ...), so slides and
    other HedgeDoc settings survive pushes.
- **On pull**, the remote block is split off:
  - `tags` merge three-way as a set (base, vault, remote) into the note's `tags` property, because
    HedgeDoc uses tags to filter the history;
  - a changed `title` is reported and doesn't rename the file;
  - other keys go to the state.

Switching an existing route to `managed`: on the first run, a body that begins with a YAML block
moves that block's keys into the state, as a planned change the dry run shows. The vault's own
frontmatter stays local in both modes.

As implemented (2026-12-04, `vulcan-app/src/hedgedoc/metadata.rs`): `remote_metadata` sits on the
profile. The leading block is split off HedgeDoc's text, the vault body and both stored bases. The
body is decided as before, and the metadata is added to that plan. A note the route leaves alone
(a conflict, or edits waiting for the other direction) keeps its metadata as it is. The state keeps
per note the agreed tags, the title HedgeDoc held, and HedgeDoc's other keys. The agreed tags are
what the side the route does not write holds (HedgeDoc's for pull routes, the vault's for push
routes, the merge for mirrors), so its edits are not mistaken for removals. A block whose title,
tags and keys already match is not rewritten for formatting alone. Imports take the block's tags
into the new note's `tags` and its other keys into the state. Creations start with a generated
block. Live sessions sync only the body and leave the block as HedgeDoc has it.
`vulcan hedgedoc create` follows the profile the same way: it renders links, writes the managed
block, uses `create_permission` unless `--permission` is given, and records both forms in the
route's state.

### Attachments

`attachments = "pull"` (default with translation), `"both"`, or `"off"`.

**Pull.** Images in a remote note whose URL is under the profile server's `/uploads/` are
downloaded into the vault's attachment folder (the attachment settings Vulcan already honors).
They are named after the upload, deduplicated by content hash, and become local embeds. The
state records upload URL and hash, so pushing doesn't upload them again. Downloads:
- only from the profile's origin;
- under a size limit;
- go through the vault write lock like every other write.

External image URLs stay as they are.

**Push (`"both"`, an explicit choice per route).** Embedded attachments the server accepts are
uploaded through `upload_image` (HedgeDoc 1 takes images by default) and linked by their upload
URL. The state maps content hash to upload URL, so each file is uploaded once. A changed file is a
new upload.

Push is opt-in because an upload can be read by anyone with its URL, whatever the note's
permission, and HedgeDoc's API can't delete uploads. The dry run lists every file that would be
uploaded, and uploads that are no longer referenced are reported, not deleted.

**Not uploaded.** Attachments the server refuses, and every attachment under `"pull"`, render as
their label followed by "(in the vault)". The span map restores the embed on pull.

**Image sizes.** Obsidian's `![[a.png|200]]` and `|200x100` translate to and from HedgeDoc's
`![](url =200x)` and `=200x100`.

As implemented (2026-12-04): `vulcan-app/src/hedgedoc/attachments.rs`, over
`Api::download_upload` in `hedgesync-core`. The state's `attachments` table maps upload URL to
vault path and content hash. Transfers happen before rendering (a pull downloads the uploads a
changed HedgeDoc text names; a push under `"both"` uploads the embedded images HedgeDoc lacks),
so rendering and unrendering only look the table up. Downloads are named after the upload,
reuse a vault file with the same hash, and take a hash suffix when the name is taken; they are
written under the write lock with the notes. An embed without alt text maps to `![](url)`, as
HedgeDoc pastes them, so the forms round-trip. The limit is 20 MiB. Uploads made while planning
a run that then stops at a conflict stay in the table. Reports list `transfers`. Live sessions
download but do not upload. Unreferenced uploads are not reported yet.

### Live sessions

A live session that copied text verbatim would undo the translation: wikilinks would go into
HedgeDoc and URLs into the vault. Sessions on notes of a translating route therefore use the same
machinery, character-level as sessions merge now:
- each remote event maps the change from the last remote text through the span map, as a pull
  does;
- each local change is rendered and submitted from the last remote text.

As implemented (2026-12-04): `HedgeDocDocument` keeps, for a translating or managing profile, the
pair the route last agreed on (both forms and their spans), and shows the live loop the vault form
of HedgeDoc's text. A remote event is mapped through the pair (`Rendering::to_host`). A local
change is merged from the pair's HedgeDoc form of the last shared text to the rendering of the new
one, below HedgeDoc's metadata block, which sessions leave as it is. Stopping records both forms
and the spans in the route's state, so the next run finds the pair in sync. Links to notes bound
while a session runs render as labels until it restarts.

### Other clients of the same notes

The HedgeSync Obsidian plugin syncs bound notes verbatim. If it held a session on a note that a
translating Vulcan route also syncs, it would write URLs into the vault file and wikilinks into
HedgeDoc. To let it translate the same way, the generic part goes into `hedgesync-core`, which the
plugin runs as WASM:
- `hedgesync-core` gets the span-map translation of a remote change into a host-form change: a
  pure function over the two bases, their spans, the new remote text and an unrender callback;
- each host keeps what is host-specific: parsing links, resolving them, and its vault's link
  style.

Until the plugin uses it, a note should be synced by one of the two. This is documented, since
neither side can detect the other.

As implemented (2026-12-05): the rendering rules themselves moved too, so both hosts write the
same HedgeDoc form. `hedgesync_core::links` parses a body's links and renders and unrenders them;
the host answers resolution, bindings, other notes' headings, how it names a new link, and
uploads through `LinkHost`. Vulcan's `LinkContext` is such a host, over its resolver and route
state, and the WASM build exports the same translation for the plugin.

### Deletions and renames

- Deleting a vault note never deletes the HedgeDoc note. The route drops the pair from its state
  and reports it. Deleting remotely stays an explicit `vulcan hedgedoc delete`.
- A note deleted or made unreadable in HedgeDoc keeps its vault copy, reported as `unavailable`
  (existing behavior).
- A rename in the vault keeps the binding. The remote title follows on the next push under
  `managed` metadata.

### What hedgesync-core adds

- HedgeDoc 1's heading-id function, verified against 1.10.x, so heading links translate both ways.
- The span-map translation described under "Other clients".
- Already there: conditional downloads by ETag (`download_if_changed`, an empty 304 for an
  unchanged note) and HTTP/2. With them, a route over hundreds of notes checks every note without
  transferring it. This needs moving Vulcan's pin past a848222.

### Order of work

1. `hedgesync-core`: heading ids, the span-map translation, and moving Vulcan's pin up.
2. Vault side: `render` and unrendering over the resolved-link index, the per-note state, `links =
   "translate"`, `remote_metadata = "managed"`, `create_unbound`, the run order. Tests against
   `hedgesync-testserver`, including round-trip property tests.
3. Live sessions over the same translation.
4. Attachments: pull, then push under `"both"`.
5. The Obsidian plugin translating through the core.

### Decided (2026-12-03)

- Both directions are first-class; the vault form is canonical, and untouched text round-trips
  exactly through the span map.
- The new behavior is opt-in per route (`links`, `remote_metadata`, `attachments`), so existing
  routes and their bases keep working. Switching `links` to `translate` on a synced route causes
  one push that renders the links. Remote text that never contained URLs unrenders to itself, so
  the first pull changes nothing.
- No automatic remote creation outside a route, no automatic remote deletion, no automatic
  renames from remote titles.
- Attachments are pulled by default and pushed only on request.
