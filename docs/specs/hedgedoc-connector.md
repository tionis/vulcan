# HedgeDoc connector

**Status:** Decided 2026-12-01; implemented 2026-12-02 (see "Implemented"). Roadmap 15.8 (HedgeDoc).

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
stop request the session polls every 200 ms, so it works wherever the session runs. Starting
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
