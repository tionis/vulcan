# Web co-editing design (R2: roadmap 14.1, 16.5)

Status: design, 2026-12-25. No code yet. This is the design step of package R2 in
[`docs/roadmap-ready.md`](../roadmap-ready.md); it refines [`docs/specs/web-app.md`](../specs/web-app.md)
§6 against the code as it stands and was reviewed adversarially before any implementation (§14).
Where it settles something §6 left open, the spec is updated when the matching step lands, not
before.

## 1. Goals and non-goals

**Goals.** Several people (and agents) edit one note at once in the web app, each seeing the
others' text, cursors and selections live; the `.md` file stays canonical and receives the shared
text through the ordinary note-write workflow; writes from anywhere else reach open editors without
loss; a crash of the serving process loses at most the last second of typing; an editor that loses
its connection keeps working and merges on reconnect.

**Non-goals for milestone 2.** Realtime co-editing between two devices that each run their own
Vulcan (they converge through files and sync, §11); offline persistence in the browser across a
page reload (16.6 candidate); rich-text or block editing; syncing Yjs state anywhere (the update
log is device-local); live preview, completion and the properties form (R9, built on this editor).

## 2. The pieces

```
browser tab ── CodeMirror 6 ── y-codemirror.next ── Y.Doc ── VulcanProvider (y-websocket protocol)
                                                                     │  WS <endpoint>/app/collab?vault=&path=
listener process (daemon's named MCP listener, or `vulcan mcp --transport http`)
  vulcan-daemon::collab_ws   upgrade, auth, frames  ──►  per-note actor (one task per open note)
  vulcan-app::collab         CollabDoc: yrs Doc + Awareness, protocol, LiveDocument impl,
                             CollabFile host (flush, outside writes), update log, recovery
  vulcan-app::notes          note-write workflow (permission, plugin hooks, mdbase, CAS write,
                             rescan, auto-commit)
  vulcan-app::integrations   sessions (claim), live (LiveDocument, LiveText)
```

Business logic (the document, protocol handling, flush, merge, log, recovery, authority checks) is
synchronous and lives in `vulcan-app::collab`, following the contributor boundary rule. The daemon
crate only upgrades connections, moves frames between sockets and the actor, and schedules blocking
work with `spawn_blocking`. Nothing in `vulcan-core` changes beyond what the note-write workflow
already offers.

## 3. Versions

Pinned exactly in `web/package.json` (no ranges; the lockfile is committed) and in the workspace
`Cargo.toml`:

| Package | Version | Why this one |
|---|---|---|
| `yrs` (Rust) | `=0.28.2` | Current release; ships `yrs::sync` (y-websocket sync and awareness messages, `Awareness`, `Protocol`), so no second crate is needed. Encodes and decodes the Yjs v1 update format the browser's Yjs 13 speaks. Pinned exactly because pre-1.0 minors break the API. |
| `yjs` | `13.6.33` | Latest stable 13.x. Yjs 14 is in beta (`14.0.0-16`) and changes internals that y-codemirror.next and y-protocols do not yet declare support for (their peer range is `^13.5.6`). Revisit when 14 is stable and the binding supports it. |
| `y-protocols` | `1.0.7` | The sync and awareness encoders the provider uses; the version y-websocket 3.1 depends on. |
| `y-websocket` | `3.1.0` | Client only (the 3.x line split the Node server out, which we do not use). We use its `WebsocketProvider` for reconnect with backoff, the sync handshake and awareness, with `disableBc: true` (no BroadcastChannel between tabs: every tab goes through the server and its authority) and custom message handlers for Vulcan's messages (§5.3). |
| `lib0` | `0.2.121` | Encoding helpers for the custom messages; matches what yjs 13.6.33 resolves. |
| `y-codemirror.next` | `0.3.6` | The CodeMirror 6 binding: text sync, remote cursors and selections from awareness, and `yUndoManagerKeymap` (undo that only undoes your own edits). |
| `@codemirror/state` | `6.7.6` | Current 6.x. |
| `@codemirror/view` | `6.44.5` | Current 6.x. |
| `@codemirror/commands` | `6.11.2` | Keymaps; the default history is *not* used (Yjs undo replaces it). |
| `@codemirror/lang-markdown` | `6.5.3` | Markdown highlighting. |

`codemirror` (the meta package) is not used, to keep the bundle to what the editor needs. Version
bumps are deliberate commits that rerun the convergence tests of §13.

**Offsets.** Yjs counts text positions in UTF-16 code units; `yrs` defaults to bytes. Every server
document is created with `Options { offset_kind: OffsetKind::Utf16, .. }`, and server-side diffs use
`hedgesync_core::diff::diff`, which already yields UTF-16 lengths and never splits a surrogate pair.
A unit test with astral characters (emoji, CJK extension B) on both sides guards this.

## 4. The document

- **One `Y.Doc` per open note per process**, with one root `Y.Text` named `content` holding the
  whole note, frontmatter included (§9.1). Any other root a client creates is never materialized;
  updates that add other roots close the connection (§8.3).
- **Normalized text.** The document holds the file's text decoded as UTF-8, without a byte-order
  mark, with line endings normalized to `\n`. CodeMirror counts `\r\n` as one position while Yjs
  counts two, so a CRLF in the shared text would shift every binding position after it. The file's
  original style (BOM present, CRLF if most line breaks were CRLF) is recorded at seeding and
  reapplied on every flush; outside writes are normalized the same way before they are diffed in.
  A file that is not valid UTF-8 cannot be co-edited (§9.3).
- **Epoch.** Each document has an epoch, a ULID minted when it is seeded from the file. The epoch
  names one Yjs history: a client may sync its local `Y.Doc` with the server's only when both carry
  the same epoch. Two documents seeded separately from the same text are different histories, and
  syncing them would duplicate the whole text. The epoch survives a crash (the update log replays
  the same history) and parking (§6.4); it ends only when the document is discarded.
- **Seeding** inserts the normalized file text in one transaction with a fixed server client id per
  epoch, so replaying the log rebuilds the identical items.

## 5. Protocol

### 5.1 Endpoint and upgrade

`GET <endpoint>/app/collab?vault=<id>&path=<note path>` with `Upgrade: websocket`. The hyper-based
listener (`mcp_transport`) handles the request like any other up to authentication: the synchronous
handler authenticates (web session cookie or bearer token, as `/app/api`), resolves the vault and
the person's profile, checks the path (§8), and decides the mode (`edit` or `read`). Only then does
the adapter answer `101` and take the connection over with `hyper::upgrade::on`, wrapping it in
`tokio_tungstenite::WebSocketStream::from_raw_socket` (tokio-tungstenite 0.29 is already in the
lockfile through axum's `ws` feature). A refused request gets an ordinary JSON error before the
upgrade: 401 unauthenticated, 404 for a note that is missing or outside the read paths (the same
answer, as everywhere in the app), 403 for a cross-origin request, 409 `not_coeditable` (§9.3),
503 with `Retry-After` when a limit is reached (§10).

**Origin.** Browsers always send `Origin` on a WebSocket handshake and `SameSite=Strict` does not
stop cross-site WebSocket hijacking from a same-site page. For a cookie-authenticated upgrade the
`Origin` header is required and must equal the listener's origin; a bearer-authenticated upgrade
(a program) may omit it. CSP `connect-src 'self'` covers same-origin `ws:`/`wss:` in current
browsers; the Playwright run (§13) fails on any CSP violation, so this is checked, not assumed.

Each open collab connection holds a stream slot (§10) and leaves the request limit once upgraded.

### 5.2 y-websocket messages

Frames are binary, as y-websocket sends them: `varUint messageType` then the payload.

- `0` sync: step 1 (state vector), step 2 (missing updates), update. On connect the server sends
  step 1 and answers the client's step 1 with step 2. In `read` mode the server answers the
  client's step 1 but discards every step 2 and update the client sends.
- `1` awareness: cursor, selection and the `user` field. See §8.4 for what the server rewrites.
- `3` query awareness: answered with the full awareness state.
- `2` auth: not used by the server; the client ignores it.

### 5.3 Vulcan messages (type `100`)

The provider registers a handler for type `100`, a JSON payload (`varString`):

- server → client `hello`: `{t: "hello", epoch, mode: "edit"|"read", reason?, path, maxBytes}`
  first on every connection and again whenever mode or path changes (a profile change, a rename,
  an orphaned note).
- client → server `resume`: `{t: "resume", epoch}` sent by the client before its sync step 1
  when its `Y.Doc` already has content from an earlier connection. If the epoch matches the
  server's (live or parked, §6.4) the ordinary sync proceeds. If not, the server answers
  `{t: "stale", epoch}` and the client must not sync its document (§6.5).
- server → client `ack`: `{t: "ack", clock}`: the highest clock of this client's own updates the
  server has applied *and written to the update log*, sent at most every 250 ms while the client
  has unacknowledged updates. The client uses it to know whether it holds edits the server may not
  have (the disconnect warning and the stale path, §6.5).
- server → client `status`: `{t: "status", saved: bool, flushedAt?, error?, commit?}`: whether the
  file holds the current text, and why not (a refused flush, §6.2).
- server → client `closing`: `{t: "closing", reason}` before a deliberate close: `deleted`,
  `orphaned`, `revoked`, `shutdown`, `limit`. Close codes mirror it (4410, 4404, 4403, 1001, 4429).

## 6. Server lifecycle

### 6.1 Opening

The first `edit` connection for a note with no document:

1. claims the note in `integrations::sessions` with `connector = "app"`, `holder = "app"` (or
   `"daemon"` when the daemon hosts it), `remote_url = "<endpoint>/app/<vault>/n/<path>"`. If the
   claim fails (`state_locked`: a HedgeDoc share, an editor's live session, or another Vulcan process
   already co-editing the note) the connection is accepted in `read` mode with `reason: "held"` and
   the holder from the session record, and the app shows a read-only view that follows
   `vault.changed`; no document is created;
2. looks for a parked document or an update log for the path (§6.4, §6.6) and revives it;
   otherwise seeds a new document from the file (§4);
3. spawns the actor.

A `read` connection never creates a document by itself: with no document it is answered
`{mode: "read", reason: "not_open"}` and the client shows the rendered note, upgrading to the live
document when it learns one exists (the `presence` event of §12).

### 6.2 Flushing

The actor holds `flushed`, the normalized text the file is known to hold, with `flushed_hash`, the
file's BLAKE3 hash as last read or written. A flush is due:

- 2 s after the last change (quiet period);
- at most 30 s after the first unflushed change while typing continues;
- when the last `edit` connection leaves;
- on graceful shutdown (§6.7);
- before a Vulcan move or delete of the note (§9.4).

A flush takes a snapshot `T` of the document text, denormalizes it (BOM, CRLF) and runs, on a
blocking thread, `mcp_notes::note_set` with `expected_hash = flushed_hash`,
`preserve_frontmatter = false`, under the flush authority (§8.2). The actor keeps applying updates
meanwhile. Outcomes:

- **Written.** `note_set` returns the content `W` actually written; plugin hooks and mdbase
  lifecycle rules may have changed it. `flushed := normalize(W)`, `flushed_hash := hash(W)`. If
  `W != T` the difference is applied to the document as an outside write with base `T` (§6.3), so
  editors see what hooks added. The update log is compacted (§6.6). `status {saved}` goes out once
  the document text equals `flushed`.
- **Stale** (`expected_hash` no longer matches: something wrote the file meanwhile). The outside
  write is merged in first (§6.3), then the flush is retried at once. A flush never overwrites a
  file whose contents it has not merged.
- **Refused** (permission revoked, mdbase validation, a hook's veto, I/O). The document keeps its
  text, `status {saved: false, error}` tells editors why, and the flush is retried on the next
  change and every 60 s. The document is not discarded while unflushed (§6.4).

Commits. Intermediate flushes pass `no_commit = true`; the flush on last disconnect and on
parking passes `no_commit = false`, so `AutoCommitPolicy` decides as for any write (per-write
strategy commits once per editing session, batched strategy waits for quiet). Every flush records
write attribution for each person who contributed since the previous commit (§8.2), so a batched
commit names them all. With per-write auto-commit, a crash between intermediate flushes leaves
uncommitted text on disk, which the next commit or batched worker picks up; Git sync defers a pull
touching that file until it is committed (none-mode, step 2), as for any uncommitted edit.

### 6.3 Outside writes

Anything else that writes the file (Obsidian, Git sync, the CLI, an agent's `note_patch`, a
connector route, a restore from history) is seen by the actor, which compares the file's hash with
`flushed_hash` every 250 ms (a stat first, hashing only when size or mtime changed; only open notes
are watched, and the daemon's watcher, when present, wakes the actor early). On a difference:

1. read the file `F` (normalized); if it is unchanged after normalization, only `flushed_hash`
   moves;
2. merge: the file moved from `flushed` to `F`, the document moved from `flushed` to `D`. The
   document becomes `merge(base = flushed, local = F, current = D)` (the three-way merge
   `LiveText` uses, `hedgesync_core::merge`), applied to the `Y.Text` as the minimal diff
   `diff(D, merged)` in one transaction with origin `outside`;
3. `flushed := F`, `flushed_hash := hash(F)`; editors see the change arrive as an edit.

The actor's single thread makes steps 1–3 atomic with respect to editor updates. This is exactly
`LiveText::sync` with the file as the local copy and the Yjs document as the `LiveDocument`; the
implementation reuses `LiveText` by implementing `LiveDocument` for `CollabDoc` (§7) rather than
writing a second merge.

Removing the read-side race: the note-write workflow writes only while the file still holds the
expected text (checked under the vault write lock), so two Vulcan writers never overwrite each
other. A writer outside Vulcan that does not take the lock (an editor saving at the same instant)
can still lose to the flush's atomic rename in the microseconds between the recheck and the
rename; this is the same window every Vulcan write has today and is not widened here. After every
flush the actor rereads the hash; anything other than `hash(W)` is handled as an outside write
with base `T`, so it is at worst the outside writer's save that is lost, never the document's text.

### 6.4 Leaving, parking and discarding

When the last connection leaves, the actor flushes with commit. Once flushed and quiet for 60 s it
**parks**: it drops the in-memory document but keeps the update log, compacted to one update, with
`flushed_hash` and the epoch in its header, and releases the session claim. A parked document is
revived (same epoch, same history) when a client resumes with its epoch or when anyone opens the
note within the retention period (24 h, `[web] collab_park_hours`); on revival the file is compared
with `flushed_hash` and any outside write merged as in §6.3 before the first sync. After the
retention period the log is deleted and the epoch ends.

An unflushed document (its last flush refused) does not park: it stays in memory with its claim
until it flushes, its retention period passes, or someone discards it, and it appears in
`vulcan doctor` as `collab_unflushed` with the reason. After retention, its text is kept as a
recovery record (§6.6), never dropped.

### 6.5 Clients through disconnects

The client keeps editing its local `Y.Doc` while disconnected (y-codemirror keeps working; the
editor shows "offline, n unsaved changes"). On reconnect the provider sends `resume` with its
epoch:

- **Same epoch** (the server document is live, parked, or recovered after a crash): the ordinary
  Yjs sync. Yjs deduplicates by item id, so edits the server already had are not applied twice and
  nothing is duplicated, whatever was acknowledged.
- **Stale epoch** (the document was discarded, or this is another process): if every local update
  is acknowledged (`ack.clock` covers the client's own clock), the client discards its document and
  syncs fresh; nothing is lost because the server had it all. If not, the client never merges
  automatically, since it cannot know which unacknowledged edits reached the file: it keeps its
  text, opens the note read-only, and offers "Save my version as a copy" (creates
  `<name> (offline copy <date>).md` through the create route, under the person's write
  authority) and "Discard". The 24 h parking makes this path rare.

`beforeunload` warns while the client holds unacknowledged updates, since a reload loses them
(no browser persistence in milestone 2).

### 6.6 The update log and crash recovery

Per document, in device-local operational state
(`device_state::path(paths, "collab/<key>.ylog")`, the same keying as sessions; never inside the
vault, never synced):

- a header: format version, vault path, note path, epoch, server client id, `flushed_hash`, the
  line-ending and BOM style, and the profiles and people who contributed since the last commit;
- frames: `u32 length | u32 crc32 | Yjs v1 update`, one per applied update (local editors' and
  outside-write transactions alike), appended before the update is acknowledged or broadcast;
- a sidecar `<key>.base`: `flushed` itself, written with `durable_file::replace` at each flush,
  needed to merge an outside write into a recovered document.

Durability: frames are written immediately and `fsync`ed in groups at most every 250 ms; `ack`
is sent only after the frame is synced. A process crash loses nothing acknowledged; a power loss
loses at most the unsynced group, which no client was told was safe. Compaction after each
successful flush or every 1,000 frames replaces the log atomically with one frame holding the
full state (`encode_state_as_update_v1` from the empty state vector).

**Recovery** runs when the listener starts serving a vault and when a note with a log is opened:

1. read the header; truncate a torn last frame (bad length or crc); replay the frames into a
   document with the recorded client id; the result has the original epoch and items;
2. compare the file with `flushed_hash`:
   - equal: the document is newer than the file or the same; it becomes a live document (no
     clients yet) and flushes under the recorded authority, rechecked now (§8.2);
   - different: merge the file in as an outside write with base `<key>.base` (§6.3), then flush;
   - the file is gone: the document becomes an *orphan* (§9.4);
3. a log that cannot be read (unknown version, corrupt header) is moved aside to
   `collab/broken/` and reported by `vulcan doctor` (`collab_recovery_failed`), never replayed
   partially into the file.

A recovered document keeps its epoch, so clients that were connected when the process died resume
without duplication (§6.5).

### 6.7 Shutdown

On graceful shutdown the collab host stops accepting upgrades, sends `closing {shutdown}`, flushes
every document with commit (bounded by 10 s overall, before the listener's 2 s response grace),
and syncs the logs. Anything not flushed in time stays in its log for recovery.

## 7. Integration with live sessions

- `CollabDoc` implements `LiveDocument`: `connector()` is `"app"`, `text()` the normalized
  document text, `merge(base, local)` applies `diff(text, merge(base, local, text))` to the
  `Y.Text`, `replace` sets the text by a diff, `next_event` reports `Changed` when editors changed
  the document, `flush` is a no-op (editors are local to the process), `record_agreed` writes the
  `.base` sidecar. The *file* is the local copy, as in `run_file_session`.
- The host is not `run_file_session` itself: that writes the file directly with
  `secure_write_atomic` after every remote change, while co-editing must write through the
  note-write workflow and only when a flush is due. `CollabFile` is a second host over `LiveText`
  with the same structure (claim, tick, sync) whose write step is §6.2.
- **Exclusion.** The claim makes the app, `vulcan hedgedoc share` (terminal or daemon), an
  editor's HedgeDoc session and another listener process mutually exclusive per note, whichever
  comes first. HedgeDoc routes already skip claimed notes (`hedgedoc/mod.rs`), so a HedgeDoc pull
  is deferred until the document parks rather than merged; other connectors' route writes are
  outside writes (§6.3). `vulcan hedgedoc sessions` lists app claims too, and
  `vulcan hedgedoc stop <note>` on an app claim makes the actor flush, send `closing {revoked}` and
  release, which is how a person takes a note over for HedgeDoc.

## 8. Authority

### 8.1 Per connection

Every check uses the profile that bounds the caller in the app (the person's
`[hub.humans.<name>] profile`, capped by the listener's ceiling, or the bearer grant's profile),
the same guard `web_api` builds.

- **Join** needs read access to the path; otherwise 404 before the upgrade.
- **Edit** needs `check_write_path` as well (the same check `note_set` makes); otherwise the
  connection is `read`: the server discards its sync step 2 and updates and does not acknowledge
  them. The client also sets CodeMirror read-only, but the server is what enforces it.
- **Changes of authority.** The actor rechecks each connection's authority at least every 5 s and
  on every flush (reusing the profile-generation check that ends `/app/live` streams). A lost write
  grant turns the connection to `read` with a new `hello`; a lost read grant closes it (4403). A
  signed-out session or expired grant closes it.

### 8.2 The flush's authority

The document's text is authorized by construction: only `edit` connections' updates are applied,
and outside writes came through their own authority. The flush still needs one profile to run the
note-write workflow (permission check, plugin hooks, attribution):

- it runs under the profile of the most recent contributor whose connection still has write access
  (contributors are recorded per update in the actor and in the log header);
- if no contributor still has write access, the flush is refused (`status {saved: false,
  error: "no editor may write this note now"}`) and the document is kept as unflushed (§6.4);
- write attribution records every contributor since the last commit, so a batched commit carries
  all of them, as batched commits do for MCP clients.

This means a contributor whose grant was revoked after typing can have that text written under
another editor's authority. That editor saw the text in their editor, and the alternative (dropping
the revoked person's edits from a merged CRDT text) is not possible without losing others' edits
that depend on them. See open question Q1.

Trusted-commit rules (10.8) bind configuration and scripts, not note content; a flush is an
ordinary note write and needs no signature. Plugin note-write hooks run as for any `note_set`,
under the vault's sandbox tier.

### 8.3 Untrusted input

Every frame is bounded (1 MiB per WebSocket message, `maxBytes` text cap per document, §9.3) and
decoded in full before it is applied. An update that fails to decode, would push the document over
its encoded-size cap (8 × `maxBytes`), or integrates into a root other than `content` closes the
connection (4400) and is not logged. Pending updates the server cannot integrate yet (missing
dependencies) count towards the cap; more than 1,000 pending structs closes the connection.

### 8.4 Presence

Awareness entries are accepted only for the client ids bound to that connection (the first id a
connection uses is bound; at most 2 per connection for a page that recreated its document). The
server overwrites `user.name` (the person's name from `[hub.humans]`, or the grant's client name)
and `user.color` (derived from the name), and passes on only `cursor`/`selection` (relative
positions) and `user`; other fields are dropped. A connection that leaves has its entries removed
for everyone at once. Awareness messages are limited to 20 per second per connection (excess
dropped, not queued). A `read` connection may publish presence (people like to see who is
watching).

## 9. Cases

### 9.1 Frontmatter

The whole file is one `Y.Text`; the frontmatter is edited as YAML text in the editor. Splitting it
off (as the HedgeDoc connector does) would add a second channel with its own merge seam for no
gain: mdbase validation and hooks see the whole file at flush either way. R9's properties form
edits the frontmatter by applying minimal text diffs to the same `Y.Text`, so a form edit and a
person typing in the YAML merge like any two edits. A flush that mdbase rejects (invalid
frontmatter for a managed collection) is a refused flush (§6.2): the text stays, editors see the
validation message, and the next valid edit flushes.

### 9.2 Agents

An agent's `note_patch` or `note_set` on an open note writes the file through the workflow and
reaches editors as an outside write within 250 ms; it never waits for the editors. An agent may
also join over the WebSocket with a bearer token like any client. `expected_hash` on agent writes
compares against the file, which may lag the document by up to the quiet period; agents that read
through `note_get` see the file, not unflushed editor text. Open question Q3.

### 9.3 Large and odd notes

`maxBytes` defaults to 1 MiB of text (`[web] collab_max_note_bytes`). A larger note, a non-UTF-8
file, or a file that is not a note (`.canvas`, drawings) answers 409 `not_coeditable` and the app
shows it read-only with a notice. A note that grows past the cap while open stops accepting
updates that would exceed it (the update is discarded and the editor told by `status`). The
server diff (`hedgesync_core::diff`) has a work budget and falls back to replacing the changed
middle on huge rewrites; in Yjs a concurrent insert inside a replaced range survives (deletes do
not remove concurrent inserts), so the fallback can misplace text but not lose it.

### 9.4 Renames and deletes while open

- **Vulcan move** (the app's move route, `note move`, MCP `note_move`, refactors): the move
  workflow checks for an app claim on the source; the actor flushes first, then the move runs; the
  actor claims the destination, re-keys its log, keeps its epoch and sends `hello` with the new
  path. Clients change their address without resyncing. The move's link rewrites in *other* open
  notes are outside writes to those notes.
- **Vulcan delete**: the delete preview reports open editors (`live_editors: n`); the delete flushes
  nothing further, sends `closing {deleted}` and parks the log as a recovery record for the
  retention period.
- **Outside rename or delete** (Obsidian, Git, a shell): the file disappears. Within the next scan,
  if a new note appeared whose hash equals `flushed_hash`, it is taken as the rename and handled as
  a Vulcan move. Otherwise the document becomes an **orphan**: flushing stops, editors get
  `hello {mode: "read", reason: "orphaned"}` and the choices "Recreate here" (creates the note at
  the old path with the document text, through the create route) and "Save as copy"; the log stays
  as a recovery record. `vulcan doctor` reports orphans and recovery records
  (`collab_recovery`), and `vulcan web collab recoveries [--restore|--discard]` lists, restores or
  drops them (CLI over a `vulcan-app::collab::recovery` service).

### 9.5 Several processes and devices

- Two Vulcan processes on one device serving the same vault (the daemon's listener and a separate
  `vulcan mcp --transport http`): the claim makes the second one read-only for notes the first is
  co-editing, with a notice naming the holder.
- Two devices with their own Vulcan: each co-edits its own document; the texts meet through the
  files and sync. Concurrent edits to one note on two devices are a Git divergence handled by
  `sync.branch_pull` (merge, rebase or pause), exactly as for edits made in Obsidian on both. To
  co-edit in realtime, people connect to the same listener (a named remote). The update log never
  leaves its device.
- A sync pull that changes an open note is an outside write (§6.3); a pull touching a note with
  uncommitted flushed text is deferred by Git sync until it is committed.

## 10. Limits

| Limit | Default | Over it |
|---|---|---|
| Collab connections per process | count against the stream limit (128) | 503, `Retry-After: 5` |
| Open documents per vault | 64 (`[web] collab_max_documents`) | 503 `collab_busy` for a new one; parked documents do not count |
| Connections per document | 32 | 503 |
| Connections per person or grant | 16 | 503 |
| Text per document | 1 MiB | 409 `not_coeditable`, or the update discarded |
| Encoded document | 8 × text cap | connection closed (4400) |
| WebSocket message | 1 MiB | connection closed (1009) |
| Awareness messages | 20 /s per connection | dropped |
| Update log | compacted at 1,000 frames or each flush; 64 MiB per vault of logs | over the vault total, new documents are refused (503) and `doctor` warns |

The keep-alive is a WebSocket ping every 15 s; a connection silent for 45 s is closed and its
presence removed.

## 11. Client

- `web/src/lib/collab/provider.ts`: wraps `WebsocketProvider` (`disableBc: true`, the app's
  backoff of 1 s doubling to 60 s) and adds the type-100 handler: `hello` (epoch, mode, path),
  `resume`/`stale` (§6.5), `ack` (tracks the acknowledged clock), `status`, `closing`.
- `web/src/lib/collab/editor.ts`: a CodeMirror 6 `EditorView` with `yCollab(ytext, awareness,
  {undoManager})`, the Markdown language, `EditorState.readOnly` from the mode, and a keymap with
  `yUndoManagerKeymap` instead of the default history.
- `web/src/views/EditNote.svelte` at `/app/<vault>/e/<note path>` (a new client route; the note view
  gains an Edit action when the person may write): the editor, the status line (saved, saving,
  offline with n unsaved changes, read-only and why, refused flush with the reason), and the people
  present.
- `presence` on `/app/live` (§5 of the spec): `{vault, path, people: [{name, color, mode}]}` when
  someone joins or leaves a document, filtered by read paths, so note views and the explorer can
  show who is editing.
- No `Y.Doc` persistence in the browser (IndexedDB is 16.6); `beforeunload` warns about
  unacknowledged edits.

## 12. Where the code goes

- `vulcan-app/src/collab/`: `doc.rs` (`CollabDoc`, normalization, epoch, `LiveDocument`),
  `protocol.rs` (decode/encode over `yrs::sync`, Vulcan messages, input bounds), `awareness.rs`
  (binding and rewriting), `host.rs` (`CollabFile`: flush scheduling, outside writes, authority
  rechecks; a synchronous state machine driven by `tick(now)` and `on_frame`, so tests drive it
  without sockets or clocks), `log.rs` (update log and compaction), `recovery.rs` (recovery,
  orphans, the recovery-record service).
- `vulcan-daemon/src/collab_ws.rs`: upgrade on the hyper listener, socket tasks, one actor task per
  document, `spawn_blocking` for flushes and file reads, limits, shutdown.
- `vulcan-app/src/web_api` gains the `presence` live event and `live_editors` in previews;
  `vulcan-app::notes` move gains the claim check (§9.4).

## 13. Testing

**Rust unit tests (`vulcan-app::collab`).**

- Offsets: edits with astral characters and CJK from both sides converge byte-identically.
- Normalization round trip: CRLF, BOM, mixed endings, trailing newline or not.
- `CollabFile` state machine with a fake clock: quiet-period and 30 s flushes; last-disconnect
  flush with commit; stale `expected_hash` merges then retries; hook-changed content flows back;
  refused flush keeps text and retries; authority loss turns `edit` into `read`.
- Outside writes: the file changed between two editor updates, during a flush, and twice in one
  tick; each ends with file and document equal and no text lost or duplicated.
- Log: torn tail truncated; replay yields the same state vector and text; compaction preserves
  state; `ack` only after sync.
- Recovery: file unchanged, file changed (merge with `.base`), file gone (orphan), unreadable log
  (moved aside); a recovered document accepts a resumed client with the old epoch without
  duplication (two `yrs` clients simulate browsers).
- Protocol bounds: oversize message, undecodable update, foreign root, pending-struct flood,
  awareness for an unbound client id, spoofed `user` rewritten.
- Exclusion: an app claim blocks `hedgedoc share` and vice versa; HedgeDoc routes skip it.

**Property test.** Random interleavings of N simulated clients (yrs), outside writes and flushes,
with random disconnects and reconnects: at quiescence every client, the server document and the
file hold the same text, and every inserted marker string appears exactly once unless a later
delete removed it.

**Daemon tests (HTTP driver).** Upgrade authority: unauthenticated 401, hidden note 404 (same as
missing), foreign `Origin` 403, read-only profile gets `read` and its updates are dropped, write
profile edits and the file changes through `note_set` (auto-commit and attribution checked),
limits answer 503, revoked grant closes, shutdown flushes.

**Fault injection** (a `collab::faults` test hook compiled only for tests):

- kill the actor between applying an update and logging it, between logging and fsync, during a
  flush (after the write, before `flushed_hash` moves), and during compaction; restart and check
  recovery against the expected text;
- make `note_set` fail (permission, mdbase, I/O) and succeed later;
- delay the file-watch tick so an outside write and a flush race; assert the CAS path;
- drop, duplicate and reorder WebSocket frames between a simulated client and the actor; Yjs must
  still converge and acks must never cover unapplied updates;
- fill the log quota and the document limits.

**Vitest.** Provider message handling (`hello`, `resume`/`stale`, `ack` tracking, `status`), the
stale-epoch decision, the status line, read-only mode.

**Playwright** (`web/e2e/coedit.spec.ts`, against `vulcan mcp --transport http` as the other
specs):

- two browser contexts open one note; typing in each appears in the other with a remote cursor;
  after both close, the file holds both texts once;
- a note edited on disk while open appears in both editors without losing their unsaved typing;
- one context goes offline (`context.setOffline(true)`), types, comes back: its text merges once;
- a read-only profile (signin project) sees edits and cannot type;
- a note shared through HedgeDoc (the hedgesync test server) opens read-only with the holder
  named;
- the server process is killed while a client types and restarted: the client resumes and the
  file ends with everything acknowledged;
- axe and the no-console-error rule apply as in the other specs; the CSP check covers the
  WebSocket.

## 14. Adversarial review

Recorded in §15 once the reviews have run.

## 15. Review record

(Filled in by the review step.)

## 16. Open questions

(Filled in by the review step.)
