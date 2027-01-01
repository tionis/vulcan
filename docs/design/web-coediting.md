# Web co-editing design (R2: roadmap 14.1, 16.5)

Status: design, 2026-12-25, revised after two independent adversarial reviews (§15). Steps 1 (the
server core, no transport), 2 (the update log and crash recovery), 3 (the daemon transport) and 4
(the client editor, 2026-12-26) are implemented, and the settled contract is in
[`docs/specs/web-app.md`](../specs/web-app.md) §6; §18 records how the steps settled what this
design left open.
This is the design step of package R2 in [`docs/roadmap-ready.md`](../roadmap-ready.md); it refines
[`docs/specs/web-app.md`](../specs/web-app.md) §6 against the code as it stands. Where it settles
something §6 left open, the spec is updated when the matching step lands, not before. The
implementation steps are listed under R2 in the ready list and in §17.

## 1. Goals and non-goals

**Goals.** Several people (and agents) edit one note at once in the web app, each seeing the
others' text, cursors and selections live; the `.md` file stays canonical and receives the shared
text through the ordinary note-write workflow; writes from anywhere else reach open editors without
loss; a crash of the serving process loses nothing an editor was told was safe; an editor that
loses its connection keeps working and merges on reconnect without duplicating text.

**Non-goals for milestone 2.** Realtime co-editing between two devices that each run their own
Vulcan (they converge through files and sync, §9.5); offline persistence in the browser across a
page reload (16.6 candidate); rich-text or block editing; syncing Yjs state anywhere (the update
log is device-local); live preview, completion and the properties form (R9, built on this editor).

**Invariants** every part below is checked against (the reviews attacked these):

- **I1 No lost write.** Text an editor was acknowledged for reaches the file or a recovery record,
  never nowhere. An outside write to the file is merged into the document before the document is
  written back.
- **I2 No duplicated text.** Text is merged into the document either as Yjs items (deduplicated by
  id) or as a three-way merge from a base the file and the document provably shared. A merge never
  uses a base the target already moved past.
- **I3 No authority bypass.** Only updates from connections whose current profile may write the
  note are applied; only connections whose current profile may read the note receive anything.
- **I4 Bounded resources.** Every queue, document and log has a cap that closes the offending
  connection or refuses the new document; no cap is enforced by silently discarding an update.

## 2. The pieces

```
browser tab ── CodeMirror 6 ── y-codemirror.next ── Y.Doc ── VulcanProvider (y-protocols messages)
                                                                     │  WS <endpoint>/app/collab?vault=&path=&epoch=
listener process (daemon's named MCP listener, or `vulcan mcp --transport http`)
  vulcan-daemon::collab_ws   upgrade, auth, socket tasks, permits, drain on shutdown
  vulcan-app::collab         CollabDoc (yrs Doc + Awareness), update validation, protocol,
                             CollabHost actor (flush, outside writes, authority), update log,
                             recovery, recovery records
  vulcan-app::notes          note-write workflow (apply_note_set_expecting: permission, hooks,
                             mdbase, CAS write)
  vulcan-app::integrations   sessions (claim, request files), live (LiveDocument, LiveText)
```

Business logic (document, validation, protocol, flush, merge, log, recovery, authority checks) is
synchronous and lives in `vulcan-app::collab`, following the contributor boundary rule. Each open
document is driven by its own actor **thread** (not a task on the listener's two-worker tokio
runtime, which yrs applies, diffs, merges and log writes would starve). The daemon crate only
upgrades connections, moves frames between sockets and actor channels, and holds the permits.

## 3. Versions

Pinned exactly in `web/package.json` (no ranges; the lockfile is committed) and in the workspace
`Cargo.toml`:

| Package | Version | Why this one |
|---|---|---|
| `yrs` (Rust) | `=0.28.2` | Current release; ships `yrs::sync` (sync and awareness messages, `Awareness`) and the public `Update::insertions`, `state_vector_lower` and `delete_set` that the validator (§8.3) needs. Encodes and decodes the Yjs v1 update format Yjs 13 speaks. Pinned exactly because pre-1.0 minors break the API. |
| `yjs` | `13.6.33` | Latest stable 13.x. Yjs 14 is in beta (`14.0.0-16`) and its dependants (y-codemirror.next, y-protocols) declare only `^13.5.6`. Revisit when 14 is stable and the binding supports it. |
| `y-protocols` | `1.0.7` | The sync and awareness encoders and decoders, used directly by Vulcan's provider. |
| `lib0` | `0.2.121` | Encoding helpers for Vulcan's messages; what yjs 13.6.33 resolves. |
| `y-codemirror.next` | `0.3.6` | The CodeMirror 6 binding: text sync, remote cursors and selections from awareness, and `yUndoManagerKeymap` (undo that only undoes your own edits). |
| `@codemirror/state` | `6.7.6` | Current 6.x. |
| `@codemirror/view` | `6.44.5` | Current 6.x. |
| `@codemirror/commands` | `6.11.2` | Keymaps; the default history is *not* used (Yjs undo replaces it). |
| `@codemirror/lang-markdown` | `6.5.3` | Markdown highlighting. |

**Not used: `y-websocket`.** Its `WebsocketProvider` sends sync step 1 and local updates the moment
the socket opens, applies any step 2 it receives, drops the connection after 30 s without an
incoming message (WebSocket pings do not count), treats close codes 4400–4499 as terminal, and has
a fixed 200 ms backoff start. Each of these breaks the epoch gate (§5.3), the keep-alive or the
limit handling, and working around all of them means replacing most of the class. Vulcan's
provider (`web/src/lib/collab/provider.ts`, about 300 lines over `y-protocols`) does what this
design needs and nothing else. `codemirror` (the meta package) is not used either.

Version bumps are deliberate commits that rerun the convergence tests of §13.

**Offsets.** Yjs counts text positions in UTF-16 code units; `yrs` defaults to bytes. Every server
document is created with `Options { offset_kind: OffsetKind::Utf16, .. }`, and server-side diffs use
`hedgesync_core::diff::diff`, which yields UTF-16 lengths and never splits a surrogate pair.

## 4. The document

- **One `Y.Doc` per open note per process**, with one root `Y.Text` named `content` holding the
  whole note, frontmatter included (§9.1), as plain string content only (§8.3).
- **Keyed by the resolved path.** The `path` parameter is resolved to the note's indexed path
  (exact case and Unicode form) before anything else; the claim, the log and the document are keyed
  on that path, and `hello` tells the client the canonical spelling. Two spellings of one file can
  never get two documents or two claims.
- **Normalized text.** The document holds the file's text decoded as UTF-8, without a byte-order
  mark, with line endings normalized to `\n` (CodeMirror counts `\r\n` as one position while Yjs
  counts two). The file's original style (BOM present, CRLF if most line breaks were CRLF) is
  recorded at seeding and reapplied on every flush; outside writes are normalized the same way
  before they are diffed in. A file that is not valid UTF-8 cannot be co-edited (§9.3).
- **Epoch.** Each document has an epoch, a ULID minted when it is seeded. The epoch names one Yjs
  history: a client may sync its local `Y.Doc` with the server's only when both carry the same
  epoch. Two documents seeded separately from the same text are different histories, and syncing
  them would duplicate the whole text. The epoch survives a crash (the log replays the same
  history) and parking (§6.4); it ends when the document is discarded or rolled over (§6.4).
- **Client ids.** Seeding uses a seed client id fixed per epoch, so replay rebuilds identical items.
  Every *process run* that hosts the document after that uses a fresh random server client id,
  recorded in the log, for its own transactions (outside-write merges). A run that lost the
  unsynced end of the log after a power failure can therefore never mint items whose ids collide
  with lost items a browser still holds.

## 5. Protocol

### 5.1 Endpoint and upgrade

`GET <endpoint>/app/collab?vault=<id>&path=<note path>[&epoch=<ulid>]` with
`Upgrade: websocket`.

**Listener changes** (`mcp_transport`, needed before anything else; today an upgrade is impossible):
`serve_connection` is built `.with_upgrades()`; `read_request` takes the request's `OnUpgrade`
from its extensions before `into_parts` discards them; `Head` gains an `Upgrade` variant through
which the synchronous handler, having authorized the request, asks the adapter to answer `101` and
hand the upgraded I/O to the collab host; the connection-limit slot and a collab permit move into
the socket task, so open WebSockets keep counting against the 256-connection limit.

The synchronous handler authenticates (web session cookie or bearer token, as `/app/api`), resolves
the vault and the caller's profile, resolves the path (§4), checks authority (§8.1), and decides
the mode (`edit` or `read`) before the upgrade. A refused request gets an ordinary JSON error:
401 unauthenticated, 404 for a note that is missing or outside the read paths (the same answer),
403 for a foreign `Origin`, 409 `not_coeditable` (§9.3), 503 with `Retry-After` at a limit (§10).

**Origin.** Whenever an `Origin` header is present, in every auth mode (cookie, bearer, tokenless
loopback), it must equal the listener's own origin exactly, port included. A WebSocket has no CORS
preflight, so the looser `localhost` rule of `http_policy` (any port) would let any page on
localhost edit through a tokenless loopback listener. A cookie-authenticated upgrade must carry
`Origin` (browsers always send it). CSP `connect-src 'self'` covers same-origin `ws:`/`wss:` in
current browsers; the Playwright run fails on any CSP violation, so this is checked.

### 5.2 Sync and awareness messages

Frames are binary, as y-protocols encodes them: `varUint messageType` then the payload. `0` sync
(step 1, step 2, update), `1` awareness, `3` query awareness. Type `2` (auth) is unused.

### 5.3 Vulcan messages (type `100`) and the epoch gate

A JSON payload (`varString`). The first frame on every connection is the server's `hello`, and
**neither side sends or applies a sync message until `hello` has settled the epoch**:

- server → client `hello`: `{t: "hello", epoch, mode: "edit"|"read", reason?, path, maxBytes,
  settled: "fresh"|"resume"|"stale", flushed?}`:
  - `fresh`: the client sent no `epoch`; it must start from an empty `Y.Doc` (it has one) and sync;
  - `resume`: the client's `epoch` equals the document's (live, parked or recovered); ordinary sync;
  - `stale`: the client's `epoch` is unknown or ended. The server sends no sync messages to this
    connection and ignores any it receives. `flushed: true` when the server knows the old epoch's
    text reached the file (its log ended with a completed flush and was discarded cleanly);
    `false` when it does not (the log was moved aside, became a recovery record, or is unknown).
  After `hello`, the server sends sync step 1 and awareness (except for `stale`).
  `hello` is sent again when mode or path changes (§8.1, §9.4).
- server → client `ack`: `{t: "ack", clocks: {<clientId>: clock}}`: per client id bound to this
  connection, the highest clock the server has applied *and synced to the update log*. Sent at most
  every 250 ms while there is anything new to acknowledge.
- server → client `status`: `{t: "status", saved: bool, flushedAt?, error?}`.
- either way `ping`/`pong`, every 10 s from the server; the client reconnects after 30 s without
  any frame, the server closes after 45 s.
- server → client `closing`: `{t: "closing", reason, retry: bool}` before a deliberate close
  (`deleted`, `orphaned`, `revoked`, `shutdown`, `limit`, `invalid_update`, `overloaded`). The
  provider reconnects only when `retry` says so; close codes are informative only.

The provider (§11) holds back its sync step 1 and every local update until `hello`, and replaces
the default sync handler with one that drops sync messages unless the connection settled `fresh` or
`resume`. The server enforces the same gate on its side, so a client that ignores it still cannot
merge a stale history into the document.

## 6. Server lifecycle

### 6.1 Opening

The first `edit` connection for a note with no live document:

1. claims the note in `integrations::sessions` (`connector = "app"`, `holder = "app"` or
   `"daemon"`). If the claim fails (a HedgeDoc share, an editor's live session, or another Vulcan
   process co-editing the note) the connection gets `hello {mode: "read", reason: "held",
   holder: {connector, holder}}` (never the session record's `remote_url`, which may be a writable
   HedgeDoc link); no document is created and the app shows a read-only view following
   `vault.changed`;
2. takes the exclusive lock on the note's log (§6.6), then revives a parked document or recovers a
   log for the path if there is one, else seeds a new document;
3. starts the actor thread.

A `read` connection never creates a document: with none live it gets `hello {mode: "read",
reason: "not_open"}`, and the client shows the rendered note until the `presence` event (§11) says
a document exists.

### 6.2 Flushing

The actor holds `base`, the normalized text the file is known to hold, and `base_hash`, the file's
BLAKE3 hash. A flush is due 2 s after the last change, at most 30 s after the first unflushed change
while typing continues, when the last `edit` connection has been gone for 5 s (a grace that absorbs
reconnects), on shutdown (§6.7), and on a flush-and-re-key request (§9.4).

A flush:

1. appends `flush_intent {T, old_hash = base_hash}` to the log, where `T` is a snapshot of the
   document text, and pauses outside-write detection (§6.3) for this note;
2. on a blocking thread, calls `notes::apply_note_set_expecting` directly (not the MCP wrapper,
   which drops the written content and stringifies error codes) with the denormalized `T`,
   `expected_hash = base_hash`, and the flush authority's profile (§8.2). This is the commit point:
   once it returns `Ok`, the file holds `W` (`NoteSetReport.content`, which mdbase lifecycle rules
   may have extended beyond `T`; plugin hooks cannot change content);
3. appends `flushed {hash(W), W}` and sets `base := normalize(W)`, `base_hash := hash(W)`. If
   `W != T`, the difference is merged into the document as an outside write with base `T` (§6.3:
   the file moved from `T` to `W`, the document from `T` to `D`), and `base` stays `W`;
4. rereads the file's hash and resumes outside-write detection. A hash other than `hash(W)` is an
   outside write with base `W`;
5. then, best effort and never undoing step 3: `refresh_cache_for_paths`, write attribution, and
   the auto-commit policy (`no_commit` for intermediate flushes; the commit-bearing flush is the
   one at last-leave or parking). A failed refresh or commit is reported through `status` and
   `record_commit_failure`, as for other writes, and does not count as a failed flush.

Outcomes of step 2:

- **Stale** (`stale_content` from `check_expected_hash`, or the recheck under the vault write lock;
  that recheck gains the same `stale_content` code as part of step 1 of the implementation): append
  `flush_aborted`, merge the outside write (§6.3), retry. Three immediate retries, then backoff from
  1 s to 60 s, so a writer that rewrites the file continuously cannot livelock the actor; editors
  see `status {saved: false, error: "the file keeps changing"}`.
- **Refused** (permission, mdbase validation, a hook's veto, I/O before the write): append
  `flush_aborted`; the document keeps its text; `status {saved: false, error}`; retried on the next
  change, at once when a move, delete or stop asks for a flush (§9.4), and every 60 s; while a
  requester waits for the flush (a move or a script's hold that asked for it, a stop or delete
  winding the document down), from 1 s doubling up to 60 s, so a file another program held open
  for a moment (Windows refuses to replace it) neither fails the requester nor keeps the note past
  its wait. A refusal that lasts the whole wait fails the move or hold as before.
  The document does not park while unflushed (§6.4).

With per-write auto-commit, a crash between intermediate flushes leaves uncommitted text on disk,
which the next commit or batched worker picks up; Git sync defers a pull touching that file until it
is committed (none-mode, step 2), as for any uncommitted edit.

### 6.3 Outside writes

Anything else that writes the file (Obsidian, Git sync, the CLI, an agent's `note_patch`, a
connector route, a restore) is seen by the actor: it stats the file every 250 ms and hashes it when
size or mtime changed, and hashes it unconditionally every 2 s (a same-size write that keeps its
mtime, as Syncthing and `rsync -t` do, is still seen). The daemon's watcher, when present, wakes the
actor early. Detection is paused while a flush runs (§6.2), so the actor never mistakes its own
write for someone else's. On a difference:

1. read the file `F` (normalized); if it equals `base` after normalization, only `base_hash` moves;
2. the file moved from `base` to `F`, the document from `base` to `D`. The document becomes
   `merge(base, F, D)` (`hedgesync_core::merge`, the merge `LiveText` uses), applied to the `Y.Text`
   as the minimal diff `diff(D, merged)` in one transaction under this run's server client id;
3. append, as one log record, the transaction's update and `base {hash(F), F}`; then
   `base := F`, `base_hash := hash(F)`. Editors see the change arrive as an edit.

The actor thread makes steps 1–3 atomic with respect to editor updates. The merge is `LiveText::sync`
with the file as the local copy and the document as the `LiveDocument` (§7); `LiveText::start`
is never used, since its empty-side rule would let an emptied file or an emptied document win
without a merge.

The merge duplicates text when both sides made the same insertion from the base (`merge("ab",
"aXb", "aXb") = "aXXb"`). I2 holds because the base is always a text the file held *and* the
document was derived from, and the document never receives the file's change other than through
this merge: the flush updates `base` to what it wrote before detection resumes, and every merge
moves `base` in the same log record as the update.

A writer outside Vulcan that does not take the vault write lock (an editor saving at the same
instant) can still lose to the flush's atomic rename in the microseconds between the recheck and
the rename; every Vulcan write has this window today, and it is not widened here. Step 4 of the
flush catches any later write.

### 6.4 Leaving, parking, rollover and discarding

When the last `edit` connection has been gone for 5 s, the actor flushes with commit. Once flushed
and with no connection for 60 s it **parks**: it compacts the log to one state update plus the
current `base` record, drops the in-memory document, stops the thread and releases the claim and
log lock. A parked document is revived (same epoch) when a client resumes with its epoch or anyone
opens the note within 24 h (`[web] collab_park_hours`); on revival the file is compared with
`base_hash` and any outside write merged as in §6.3 before the first sync. After the retention
period the log is deleted and the epoch ends with `flushed: true` recorded in the epoch index
(§6.6), so a late client gets `stale` with `flushed: true` and can discard safely.

**Rollover.** Tombstones never shrink within an epoch. When a parking document's encoded state
exceeds 4 × its text size, it parks as a fresh epoch re-seeded from `base` (the old epoch is ended
with `flushed: true`). While editors are connected, reaching the encoded cap (§10) forces the same:
flush, end the epoch, `hello {settled: "stale", flushed: true}` to everyone; clients whose updates
are all acknowledged reload fresh, the others take the copy path (§6.5).

An unflushed document (its last flush refused) does not park: it keeps its thread, claim and log
until it flushes, 24 h pass, or someone discards it, and appears in `vulcan doctor` as
`collab_unflushed` with the reason. After 24 h its text becomes a recovery record (§9.4), never
dropped; the epoch ends with `flushed: false`.

### 6.5 Clients through disconnects

The client keeps editing its local `Y.Doc` while disconnected (the editor shows "offline, n unsaved
changes"). It reconnects with `&epoch=`:

- **`resume`**: ordinary Yjs sync; Yjs deduplicates by item id, so edits the server already had are
  not applied twice, whatever was acknowledged.
- **`stale` with `flushed: true`** and every local update acknowledged (per client id): the client
  drops its document and reconnects without an epoch (`fresh`). Nothing is lost: the server logged
  every acknowledged update and the epoch ended with its text in the file.
- **`stale` otherwise**: the client never merges automatically, since it cannot know which of its
  edits reached the file. It keeps its text, opens the note read-only, and offers "Save my version
  as a copy" (creates `<name> (offline copy <date>).md` through the create route, under the
  person's write authority) and "Discard". Because sync messages never flowed on the stale
  connection, the saved text is exactly the client's own document, never a doubled one.

`beforeunload` warns while the client holds unacknowledged updates (no browser persistence in
milestone 2).

### 6.6 The update log and crash recovery

In device-local operational state (`device_state::path(paths, "collab/")`, never inside the vault,
never synced):

- `collab/epochs/<epoch>.ylog`, one log per epoch, keyed by epoch (not path, so a note deleted and
  recreated at the same path never revives the deleted note's history);
- `collab/index.json`: path → live or parked epoch, and ended epochs with `flushed: bool` and their
  end time (pruned after 30 days), rewritten with `durable_file::replace` under its own lock;
- an exclusive OS lock per log (`<epoch>.lock`, `StateLock`), held by whichever process hosts or
  recovers that epoch. Together with the session claim this makes a second process (a separate
  `vulcan mcp` beside the daemon) unable to replay, flush or compact a log another process is
  appending to.

A log is a header (format version, note path, epoch, seed client id, line-ending and BOM style)
followed by records `u32 length | u32 crc32 | kind | payload`:

| Kind | Payload | Written |
|---|---|---|
| `run` | this run's server client id | when a process starts hosting the epoch |
| `update` | Yjs v1 update, contributor (person or grant) | per applied editor update, before it is acknowledged or broadcast |
| `merge` | Yjs v1 update **and** `base {hash, text}` | per outside-write merge, one record |
| `flush_intent` | `T`, `old_hash` | before a flush writes |
| `flushed` | `hash(W)`, `W` | after the write returned |
| `flush_aborted` | reason | after a stale or refused flush |
| `snapshot` | full state update, `base {hash, text}`, contributors since the last commit | at compaction (replaces everything before it) |

Durability: records are written at once and `fsync`ed in groups at most every 250 ms. An `ack` is
sent and an editor's update broadcast to *other* clients only after its record is synced; the
server's own merge transactions are synced before they are broadcast. A process crash or power loss
therefore loses only records no client has seen or been told were safe. Compaction (after a
completed flush, or every 1,000 records) writes a new log holding `run`, `snapshot` and nothing
else, and replaces the old one atomically.

**Recovery** runs for a log with no live host: when the listener starts serving a vault (for every
indexed live epoch), and when a note with a parked or orphaned log is opened. It needs the note's
session claim and the log's lock; it skips (and retries later) any log whose lock another process
holds.

1. Replay: truncate a torn last record; apply the records in order into a document with the seed
   client id; track the latest `base` (from `snapshot`, `merge` or `flushed`) and an unmatched
   `flush_intent`.
2. Resolve an unmatched intent: if the file's hash is `old_hash`, the write did not happen (base
   unchanged); else if it is `hash(denormalize(T))`, or mdbase-extended (the file matches what an
   mdbase-validated `T` would be: the recovery reruns the validation on `T` and compares), it did
   (`base := file`); otherwise the file was written and then changed by someone else, and the
   recovery uses `base := T`, the text the flush handed over, which is the closest shared ancestor.
3. Compare the file with `base`: equal → the document is newer or the same; different → outside
   write, merged as in §6.3 (with a new `run` id); file gone → orphan (§9.4).
4. The document becomes live (no clients yet; same epoch, so clients that were connected when the
   process died resume without duplication) and flushes under the recorded contributors' authority,
   re-resolved now (§8.2). If no contributor may write any more, it stays unflushed (§6.4).
5. A log that cannot be read (unknown version, corrupt header) is moved to `collab/broken/`, its
   epoch ended with `flushed: false`, and reported by `vulcan doctor` (`collab_recovery_failed`);
   it is never replayed partially into the file.

### 6.7 Shutdown

The listener gains a drain phase before its stop signal reaches `accept_loop` (today the runtime is
shut down with a 2 s grace that would drop collab tasks mid-flush): the collab host stops accepting
upgrades, sends `closing {shutdown, retry: true}`, flushes every document with commit (10 s overall,
the actor threads outliving the tokio runtime's grace), syncs and releases the logs, then lets the
listener stop. Anything not flushed in time stays in its log, and a flush cut off mid-write is
exactly the unmatched-intent case of recovery.

## 7. Integration with live sessions

- `CollabDoc` implements `LiveDocument`: `connector()` is `"app"`, `text()` the normalized document
  text, `merge(base, local)` applies `diff(text, merge(base, local, text))` to the `Y.Text`,
  `replace` sets the text by a diff, `next_event` returns `None` (the actor is driven by its
  channel, not by blocking pulls), `flush` is a no-op (editors are local to the process), and
  `record_agreed` is a no-op (the log's `base` records hold the agreed text). The actor keeps a
  `LiveText` over it and calls only `sync(file_text)` and `applied(written)`.
- The host is not `run_file_session`: that writes the file directly with `secure_write_atomic`
  after every remote change, while co-editing writes through the note-write workflow when a flush
  is due.
- **Exclusion.** The claim makes the app, `vulcan hedgedoc share` (terminal or daemon), an
  editor's HedgeDoc session and another listener process mutually exclusive per note, whichever
  comes first. HedgeDoc routes already skip claimed notes when planning (`hedgedoc/mod.rs`), so a
  HedgeDoc pull is deferred until the document parks rather than merged; the claim of an unflushed
  document is bounded by its 24 h. Other connectors' route writes are outside writes (§6.3).
  `vulcan hedgedoc sessions` lists app claims too, and `vulcan hedgedoc stop <note>` on an app claim
  makes the actor flush, send `closing {revoked, retry: false}`, park and release.
- **Request files.** `integrations::sessions` gains a second request kind beside `stop`:
  `flush_rekey {to}`, which the holder answers by flushing, claiming `to`, and re-keying (§9.4),
  then writing a reply file the requester waits for (bounded, like `request_stop`). With `hold`, the
  holder flushes and pauses until the requester reports (§9.4, script transactions).

## 8. Authority

### 8.1 Per connection

Every check uses the profile that bounds the caller in the app (the person's
`[hub.humans.<name>] profile`, capped by the listener's ceiling, or the bearer grant's profile),
built as `web_api` builds its guard.

- **Join** needs read access to the path; otherwise 404 before the upgrade.
- **Edit** needs write access to the path as well; otherwise the connection is `read`: the server
  applies nothing it sends except awareness and acknowledges nothing.
- **Rechecks** re-resolve the profile from configuration (not just its name: `/app/live` today
  compares only the human and profile name, which misses edited profile rules) at least every 5 s,
  before every flush, and before the first broadcast after a move. A lost write grant turns the
  connection to `read` with a new `hello`; a lost read grant closes it (`closing {revoked, retry:
  false}`); a signed-out session or expired grant closes it.
- **Rules that depend on content.** When the profile's read or write rules depend on tags or
  properties (permission rules read them from the indexed file), the actor evaluates those rules
  against the **live document's** frontmatter whenever a transaction touches the frontmatter, and
  rechecks every connection *before* broadcasting that transaction. A co-editor who adds a tag that
  hides the note from a guest therefore closes the guest's connection before the guest receives the
  text that carried the tag. Joins are checked against the live document when one exists.

### 8.2 The flush's authority

The document's text is authorized by construction: only `edit` connections' updates are applied,
and outside writes came through their own authority. The flush still runs the note-write workflow
under one profile (permission check, plugin hooks, mdbase, attribution):

- the candidates are the people and grants who contributed since the last completed flush, as
  recorded per update in the log (not their connections, which may all be gone at last-leave,
  parking or recovery);
- each candidate's profile is re-resolved now, and the flush runs under the most recent contributor
  whose current profile may write the note, passed as `permission_profile` to
  `apply_note_set_expecting`, so hooks and mdbase see that profile;
- if no candidate may write any more, the flush is refused (`status {saved: false, error: "no
  editor may write this note now"}`) and the document stays unflushed (§6.4);
- write attribution records every contributor in the per-path ledger
  (`.vulcan/write-attribution.json`, which keeps the 8 most recent writers per path), so a batched
  commit names them in its trailers as it does for MCP clients; a per-write commit names the
  flush's profile.

This means text a since-revoked contributor typed can be written under another editor's authority.
That editor had the text in front of them, and dropping the revoked person's items from a CRDT text
others built on is not possible without corrupting their edits. Open question Q1.

Trusted-commit rules (10.8) bind configuration and scripts, not note content; a flush is an
ordinary note write and needs no signature.

### 8.3 Untrusted updates

Every incoming update is validated **before** it is applied, since `apply_update` cannot be rolled
back and yrs keeps an item's fields private:

- **Shape** (a small lib0 v1 pre-parser in `collab::validate`, about 200 lines, fuzzed): every item
  is string content (`ContentString`) or deleted content (`ContentDeleted`); an item without an
  origin names the root `content` as its parent (`parent = Named("content")`); no `parent_sub` (map
  keys), no parent given by id (nested types), no embeds, formats, types or subdocuments. Since no
  other root or nested type can ever be created, an item with an origin is necessarily inside
  `content`. This also keeps embeds, which would shift CodeMirror positions like CRLF does, out of
  the text.
- **Identity** (`Update::insertions`, `state_vector_lower`): every client id the update inserts
  under is bound to this connection (the first unseen id a connection uses is bound; at most 2 per
  connection, since Yjs changes a client's id on a detected collision); the run's server id and the
  seed id are reserved; for each client the update's lowest clock is at most the document's current
  clock for it (no gap), so no update ever goes pending and a writer cannot author items in another
  client's name (which would make Yjs drop that client's real edits as duplicates).
- **Size**: the bytes and the inserted text length are counted from the parsed update before
  applying; an update that would push the text past `maxBytes` or the encoded state past its cap is
  refused.

A refused update closes the connection (`closing {invalid_update | limit, retry: …}`): the client
already applied it locally, so discarding it silently would leave every later update of that client
pending and its text lost (I4). On reconnect the client resumes; an over-size document stays over
size and the client is told to save a copy.

Delete sets may delete anyone's items: an editor may delete any text, as in any editor.

### 8.4 Presence

Awareness entries are accepted only for client ids bound to the connection. The server overwrites
`user.name` (the person's name from `[hub.humans]`, or the grant's client name) and `user.color`
(derived from the name), passes on only `cursor` and `selection` (relative positions) and `user`,
and removes a leaving connection's entries for everyone at once. The server echoes a client's own
awareness back, so a lone editor still receives frames. At most 20 awareness messages per second per
connection (excess dropped: awareness is state, the next message supersedes). A `read` connection
may publish presence.

## 9. Cases

### 9.1 Frontmatter

The whole file is one `Y.Text`; the frontmatter is edited as YAML in the editor. Splitting it off
(as the HedgeDoc connector does) would add a second channel with its own merge seam for no gain:
mdbase validation sees the whole file at flush either way. R9's properties form edits the
frontmatter by applying minimal text diffs to the same `Y.Text`. A flush that mdbase rejects is a
refused flush (§6.2). Frontmatter changes also drive the content-dependent permission rechecks of
§8.1.

### 9.2 Agents

An agent's `note_patch` or `note_set` on an open note writes the file through the workflow and
reaches editors as an outside write within 250 ms; it never waits for the editors. Its
`expected_hash` compares against the file, which may lag the document by up to the quiet period,
and `note_get` reads the file, not unflushed editor text (open question Q3). An agent may also join
over the WebSocket with a bearer token like any client.

### 9.3 Large and odd notes

`maxBytes` defaults to 1 MiB of text (`[web] collab_max_note_bytes`). A larger note, a non-UTF-8
file, or a file that is not a note (`.canvas`, drawings) answers 409 `not_coeditable` and is shown
read-only. An update that would take the text past the cap is refused as in §8.3. The server diff
has a work budget and falls back to replacing the changed middle on huge rewrites; a concurrent
insert inside a replaced range survives in Yjs, so the fallback can misplace text but not lose it.

### 9.4 Renames and deletes while open

- **Vulcan move** (the app's move route, `note move`, MCP `note_move`, refactors): the move workflow
  sees the app claim on the source (or a parked epoch in the index) and sends `flush_rekey {to}`
  (§7). The holder flushes, takes the destination's claim, re-keys the index entry (logs are keyed by
  epoch, so the log itself does not move) and acknowledges; the move then runs, and the actor takes
  the move's own rewrite of links *inside* the moved note as an ordinary outside write at the new
  path. Each connection's authority is rechecked for the new path before `hello {path}` goes out;
  a connection that may not read the destination is closed as if the note were missing, so the new
  path never leaks. Parked epochs are re-keyed in the index by the move workflow itself. Clients
  resuming at the old path are resolved by epoch through the index, not by path, so they find the
  document (or `stale`) instead of a 404. The holder waits up to 10 s for its flush and then
  answers anyway: a move with an error, a delete with the recovery record. The workflow waits 15 s,
  so that answer arrives; a holder that does not answer at all makes it fail with
  `live_session_busy`.
- **Vulcan delete**: the delete preview reports open editors (`live_editors: n`); the delete sends
  `flush_rekey` with no destination, which makes the holder flush, close everyone with
  `closing {deleted, retry: false}`, and turn the log into a recovery record. The epoch ends with
  `flushed: true`.
- **Outside rename or delete** (Obsidian, Git, a shell): the file disappears. Flushing stops and,
  for a rename grace of 10 s, the actor looks once a second for a note (one a scan would index)
  whose size and hash equal the base's. Exactly one is taken as the rename and handled as a Vulcan
  move; several (a copy, a duplicate), or one another document holds, end the search at once; a
  file back at the old path within the grace is the note again. An empty base is never searched
  for. Otherwise the document becomes an **orphan**: editors get
  `hello {mode: "read", reason: "orphaned"}` with "Recreate here" (creates the note at the old path
  with the document text, through the create route) and "Save as copy"; the log stays as a recovery
  record.
- **Recovery records** live in `collab/recovery/` (the final text, path, epoch, contributors, time
  and reason), count against the log quota (§10), and are listed by `vulcan doctor`
  (`collab_recovery`) and `vulcan web collab recoveries [--restore <id> | --discard <id>]` (a CLI
  over a `vulcan-app::collab::recovery` service). They are never deleted automatically; when they
  fill the quota, new documents are refused and `doctor` says why.
- **Script transactions** (`vault.transaction()`, and each script mutation with a committer) hold
  every co-edited note they change: `flush_rekey {hold}` makes the holder flush and then leave the
  file alone until the transaction ends, so editors never see its uncommitted states (§18 "Script
  transactions").

### 9.5 Several processes and devices

- Two Vulcan processes on one device serving the same vault: the claim and the log locks make the
  second one read-only for notes the first is co-editing, and keep it from recovering logs the first
  holds.
- Two devices with their own Vulcan: each co-edits its own document; the texts meet through the
  files and sync. Concurrent edits to one note on two devices are a Git divergence handled by
  `sync.branch_pull` (merge, rebase or pause), exactly as for edits made in Obsidian on both. To
  co-edit in realtime, people connect to the same listener (a named remote). The update log never
  leaves its device.
- A sync pull that changes an open note is an outside write (§6.3); a pull touching a note with
  uncommitted flushed text is deferred by Git sync until it is committed.

## 10. Limits

Collab connections have their own semaphore (128 per process, `[web] collab_max_connections`), not
the 128 stream slots that `/app/live`, hub event streams and MCP listening share, so editors cannot
lock agents out of the hub. Each socket still holds a connection-limit slot.

| Limit | Default | Over it |
|---|---|---|
| Collab connections per process | 128 | 503, `Retry-After: 5` |
| Live documents per vault | 64 (`[web] collab_max_documents`) | 503 `collab_busy` for a new one; parked documents do not count |
| Connections per document | 32 | 503 |
| Connections per person or grant | 16 | 503 |
| Text per document | 1 MiB | 409 `not_coeditable`, or the update refused (§8.3) |
| Encoded document | 8 × text cap | the update refused; forced rollover (§6.4) |
| WebSocket message | 1 MiB | `closing {limit, retry: false}` |
| Outgoing queue per connection | 256 frames or 8 MiB | the connection is closed (`overloaded`, `retry: true`); the actor never waits for a slow socket |
| Incoming per connection | 200 updates/s, 4 MiB/s | `closing {limit, retry: true}` after a 2 s burst |
| Awareness | 20/s per connection | dropped |
| Update logs and recovery records | 1,000 records per log before compaction; 256 MiB per vault in total | new documents refused (503) and `doctor` warns |

Live actor threads are bounded by the live-document limit across vaults; parked documents cost a
file and an index entry.

## 11. Client

- `web/src/lib/collab/provider.ts`: Vulcan's provider over `y-protocols` (§3): one WebSocket,
  `hello` first, the epoch gate, sync and awareness, `ack` tracking per client id, `status`,
  `ping`/`pong` with the 30 s watchdog, `closing` with its `retry` flag, and the app's backoff
  (1 s doubling to 60 s, with jitter).
- `web/src/lib/collab/editor.ts`: a CodeMirror 6 `EditorView` with `yCollab(ytext, awareness,
  {undoManager})`, the Markdown language, `EditorState.readOnly` from the mode, and
  `yUndoManagerKeymap` instead of the default history.
- `web/src/views/EditNote.svelte` at `/app/<vault>/e/<note path>` (the note view gains an Edit
  action when the person may write): the editor; the status line (saved, saving, offline with n
  unsaved changes, read-only and why, refused flush with the reason); the people present; and the
  stale-copy, orphan and over-size dialogs.
- `presence` on `/app/live` (spec §5): `{path, people: [{name, color, mode}]}` when someone joins or
  leaves a document, filtered by read paths and the same live-document rechecks as §8.1.
- No `Y.Doc` persistence in the browser; `beforeunload` warns about unacknowledged edits.

## 12. Where the code goes

- `vulcan-app/src/collab/`: `doc.rs` (`CollabDoc`, normalization, epoch, client ids,
  `LiveDocument`), `validate.rs` (the v1 pre-parser, identity and size checks), `protocol.rs`
  (messages, the epoch gate), `awareness.rs`, `host.rs` (`CollabHost`: a synchronous state machine
  driven by `on_frame`, `on_file_event` and `tick(now)`, so tests drive it without sockets or real
  clocks: flush, outside writes, authority, limits), `log.rs` (records, group sync, compaction,
  locks, the epoch index), `recovery.rs` (recovery, orphans, recovery records).
- `vulcan-daemon/src/mcp_transport.rs`: upgrades and the drain phase (§5.1, §6.7).
- `vulcan-daemon/src/collab_ws.rs`: the upgrade handler, socket tasks with bounded queues, actor
  threads, permits.
- `vulcan-app::integrations::sessions`: the `flush_rekey` request; `vulcan-app::notes`: the
  `stale_content` code on the locked recheck, the claim check in move and delete;
  `vulcan-app::web_api`: `presence` and `live_editors`.

## 13. Testing

**Rust unit tests (`vulcan-app::collab`).**

- Offsets: edits with astral characters and CJK from both sides converge byte-identically.
- Normalization round trip: CRLF, BOM, mixed endings, trailing newline or not.
- Validation: each forbidden shape (map key, nested type, embed, format, subdocument, foreign root),
  each identity breach (unbound id, reserved id, gap, another client's clock range), over-size;
  every refusal closes and nothing is applied. `cargo fuzz` target for the pre-parser (run in the
  fuzz CI job, not `cargo test`).
- `CollabHost` with a fake clock and a fake file: quiet-period, 30 s and last-leave flushes; the
  actor's own flush is never taken for an outside write (the regression for review A1); mdbase
  `W != T` flows back once and a later reread does not duplicate it (A3); stale retries back off;
  refused flushes keep text; a commit failure after the write leaves `base` at `W` (A2); authority
  loss turns `edit` into `read`; a tag added in the live frontmatter closes a guest before the
  broadcast (B9).
- Outside writes: between two editor updates, during a flush, twice in one tick, a same-size
  same-mtime write; each ends with file and document equal and no text lost or duplicated.
- Log and recovery: torn tail; replay equals the state vector and text; a crash at every record
  boundary (before and after `update`, `merge`, `flush_intent`, the write, `flushed`, compaction),
  each recovered against the expected text with no duplication (A4); an outside revert of the file
  after a flush is not undone (A4c); a recovered epoch accepts a resumed client without duplication;
  a fresh run id after a simulated power loss keeps a browser-held lost item and a new server item
  distinct (A5); a second process cannot recover a locked log (A8); a deleted-and-recreated note
  does not revive the old epoch (A12).
- Exclusion and requests: an app claim blocks `hedgedoc share` and vice versa; HedgeDoc routes skip
  it; `flush_rekey` moves a live and a parked epoch; a resume at the old path finds the epoch.

**Property test.** Random interleavings of N simulated clients (yrs, behaving like the provider,
gate included), outside writes, flushes, disconnects, process restarts with log truncation at random
synced points, and moves: at quiescence every resumed client, the server document and the file hold
the same text, and every inserted marker string appears exactly once unless a later delete removed
it.

**Daemon tests (HTTP driver).** The listener upgrades (and refuses an upgrade on every non-collab
route); 401, 404 for hidden and missing alike, 403 for a foreign `Origin` in each auth mode
(including a `localhost` page on another port against a tokenless loopback listener); a read-only
profile's updates are not applied; a write profile edits and the file changes through the workflow
(auto-commit and attribution checked); every limit; a slow consumer is closed without stalling the
others; an edited profile rule is noticed; shutdown drains and flushes.

**Fault injection** (`collab::faults`, compiled only for tests): kill the actor at each log record
boundary and inside the write; make the workflow fail before and after the write; delay the file
watch so an outside write and a flush race; drop, duplicate and reorder frames between a simulated
client and the actor (convergence holds and acks never cover unapplied updates); fill each quota.

**Vitest.** The provider: `hello` first, the gate (no sync before `hello`, none on `stale`), `ack`
per client id, `retry` handling, the watchdog, backoff; the stale-path decision; the status line;
read-only mode.

**Playwright** (`web/e2e/coedit.spec.ts`, against `vulcan mcp --transport http` as the other specs):

- two browser contexts open one note; typing in each appears in the other with a remote cursor;
  after both close, the file holds both texts once;
- a note edited on disk while open appears in both editors without losing their unsaved typing;
- one context goes offline (`context.setOffline(true)`), types, comes back: its text merges once;
- the server process is killed while a client types and restarted: the client resumes, the file
  ends with everything acknowledged, nothing twice;
- a read-only profile (signin project) sees edits and cannot type;
- a note shared through HedgeDoc (the hedgesync test server) opens read-only with the holder named
  and no HedgeDoc URL in the page;
- axe and the no-console-error rule apply; the CSP check covers the WebSocket.

## 14. Adversarial review

Two reviewers (subagents with no view of the author's reasoning) were each told to break the first
draft (commit 4ad7dc8d), verifying claims against the code, the pinned `yrs` source, and the
client libraries' code; reviewer A on lost writes, duplicated text, flush races and recovery,
reviewer B on authority bypass, resource exhaustion and feasibility. A ran `hedgesync_core::merge`
at the pinned revision to confirm the duplication cases; B read the installed y-websocket and
y-codemirror.next. Both found the draft unbuildable as written. Every finding is recorded in §15
with its resolution in this revision or a pointer to an open question in §16.

## 15. Review record

Severity: C critical, M major, m minor. "→" gives the resolution and the section that now holds it.

**Reviewer A (data integrity)**

| # | Sev | Finding | Resolution |
|---|---|---|---|
| A1 | C | The 250 ms poll sees the actor's own flush (written before `note_set` returns, which also rescans and commits) as an outside write and merges it again: identical inserts duplicate (`merge("ab","aXb","aXb") = "aXXb"`, verified). | → Detection paused during a flush; `base` moves to `W` before it resumes (§6.2 steps 1–4, §6.3). Regression test in §13. |
| A2 | C | Errors after the write (rescan, commit) were treated as a refused flush, leaving the old base → duplication; `mcp_notes::note_set` does not return `W` and stringifies error codes; the locked recheck has no code. | → Call `apply_note_set_expecting` directly; the write is the commit point; rescan and commit are best effort afterwards; the recheck gets `stale_content` (§6.2). |
| A3 | M | The post-flush reread used base `T` instead of `W`, duplicating mdbase additions; plugin hooks cannot change content, contrary to the draft. | → Base `W` after the flush; claim corrected (§6.2 steps 3–4). |
| A4 | C | Header, `.base` sidecar and `flushed_hash` disagreed after crashes: a crash after the write, an outside-write merge not moving the base, and an outside revert to the old hash each duplicated or resurrected text. | → The base lives in the log: `merge` records carry the base in the same record; `flush_intent`/`flushed`/`flush_aborted` records; recovery resolves an unmatched intent (§6.6). Sidecar removed. Per-boundary crash tests (§13). |
| A5 | M | A fixed server client id per epoch plus broadcast-before-fsync let a recovered server reuse (client, clock) ids of lost items browsers still hold: silent permanent divergence. | → Fresh server client id per process run (`run` record); updates broadcast to others and server merges only after sync (§4, §6.6). |
| A6 | M | y-websocket sends step 1 and local updates on open and applies any step 2, so the `resume` message could not gate a stale client; the server's step 1 drew out the stale client's whole document. | → Epoch in the URL; `hello` first; neither side syncs until settled; y-websocket replaced by Vulcan's provider (§3, §5.3). |
| A7 | M | y-websocket drops connections after 30 s without an incoming message (pings invisible), so a lone editor reconnects every 30 s, each time triggering a last-leave flush and commit. | → App-level `ping`, awareness echo, 5 s last-leave grace (§5.3, §6.2, §8.4). |
| A8 | M | Recovery at listener start did not take the claim: a second process could replay, flush and compact a live log. | → Recovery needs the claim and the per-log lock (§6.6, §9.5). |
| A9 | M | "All acknowledged → discard" lost edits when an epoch ended unflushed (broken log, expired unflushed document): an ack means "in the log", not "in the file". | → `stale` carries `flushed`; discard only with `flushed: true` (§5.3, §6.5). |
| A10 | M | Moves had no mechanism: sessions offer only `request_stop`; a move rewriting links inside the note orphaned it; parked logs were not re-keyed; old-path resumes got 404. | → `flush_rekey` request (§7), move workflow re-keys parked epochs, logs keyed by epoch with a path index, resumes resolved by epoch (§9.4). |
| A11 | m | `LiveText::start`'s empty-side rule would let an emptied file or document win without a merge. | → `start` is never used; always merge against the base (§6.3, §7). |
| A12 | m | A note deleted and recreated at the same path within 24 h revived the deleted note's epoch. | → Logs keyed by epoch; delete ends the epoch into a recovery record (§6.6, §9.4). |
| A13 | m | Shutdown grace (2 s, runtime dropped at once) cannot hold a 10 s flush; no `with_upgrades`, `OnUpgrade` discarded; stat-first poll misses same-size same-mtime writes; one `ack` clock cannot cover Yjs client-id changes. | → Drain phase (§6.7); listener changes (§5.1); unconditional hash every 2 s (§6.3); per-client-id acks (§5.3). Also: close codes 4400–4499 are terminal in y-websocket → the provider's `retry` flag (§5.3). |

**Reviewer B (authority, resources, feasibility)**

| # | Sev | Finding | Resolution |
|---|---|---|---|
| B1 | C | The listener cannot upgrade (no `with_upgrades`, `OnUpgrade` discarded, no hand-over head, the connection slot released on upgrade); shutdown drops tasks after 2 s; a two-worker runtime would be starved by actors. | → Listener changes (§5.1), drain phase (§6.7), actors on their own threads (§2). |
| B2 | C | "Reject updates touching another root" is impossible with yrs (private fields, no rollback, origins carry no parent); embeds and nested types in `content` were not covered and would shift CodeMirror positions. | → A lib0 v1 pre-parser admitting only string and deleted content under root `content`, before applying (§8.3). |
| B3 | M | Client ids in sync updates could be spoofed: a writer authoring items under a victim's id makes Yjs drop the victim's real edits. | → Identity checks with `insertions` and `state_vector_lower`; reserved server ids (§8.3). |
| B4 | M | Pending updates are per document, persist through compaction and cannot be attributed, so a per-connection pending cap is unenforceable. | → Updates with gaps are refused, so nothing goes pending (§8.3). |
| B5 | M | Discarding an over-cap or read-mode update silently diverges the client; caps measured after applying cost O(document) per keystroke. | → Refuse by closing, measured from the parsed update before applying (§8.3, I4). Read-mode connections never had their updates applied and are told so by `hello`. |
| B6 | M | Tombstones never shrink: one writer can grow a document to the encoded cap and bring the per-vault log quota down for everyone. | → Rollover at parking and a forced rollover at the cap (§6.4); a per-connection incoming rate limit; quota raised to 256 MiB and counting recovery records explicitly (§10). Q4 asks about per-person insert budgets. |
| B7 | M | `resume` could not precede step 1 with the stock provider (= A6). | → As A6. |
| B8 | M | Flush authority "contributor whose *connection* still writes" refuses every last-leave, parking and recovery flush; flushing under another profile skipped profile-bound hooks and mdbase; per-write commits name one profile; the attribution ledger keeps 8 writers. | → Contributors recorded per update, profiles re-resolved now, the chosen profile passed to the workflow; attribution and trailers as the ledger allows (§8.2). Q1 stays open. |
| B9 | M | Rechecks compared profile names, not rules; tag-based rules read the file, so a tag typed in the live document reached guests until the flush (or forever if refused); `hello` after a move leaked the destination. | → Re-resolve the profile's rules; evaluate content-dependent rules on the live frontmatter before broadcasting; recheck before `hello {path}` (§8.1, §9.4). |
| B10 | M | The Origin check was cookie-only; the loopback policy admits any `localhost` port, and WebSockets have no preflight. | → Exact own origin whenever `Origin` is present, in every auth mode (§5.1). |
| B11 | M | Collab shared the 128 stream slots with `/app/live`, hub streams and MCP listening; broadcast backpressure was unspecified. | → Own semaphore; bounded per-connection queues closing on overflow (§10). |
| B12 | m | Claims keyed by the raw path string: another case or Unicode form gets a second document and bypasses the HedgeDoc exclusion. | → Resolve to the indexed path first (§4). |
| B13 | m | `hello {held}` would show the session record's `remote_url`, often a writable HedgeDoc link. | → Only connector and holder (§6.1). |
| B14 | m | Server client id reuse after power loss (= A5). | → As A5. |
| B15 | m | "All acknowledged → discard" (= A9). | → As A9. |
| B16 | m | y-websocket close-code semantics (4429 terminal, 1009 retried in a loop), the 30 s watchdog, and a fixed 200 ms backoff. | → Vulcan's provider with `closing.retry`, `ping`, and its own backoff (§3, §5.3, §11). |
| B17 | m | An unflushed document holds its claim indefinitely, so HedgeDoc routes skip the note forever. | → Bounded by the 24 h unflushed retention, then a recovery record (§6.4, §7). |
| B18 | m | The stale-flush retry "at once" could livelock against a writer that keeps rewriting the file. | → Three immediate retries, then backoff (§6.2). |
| B19 | m | `LiveText::sync` hands back text every tick and `next_event` blocks: it does not fit an actor as is. | → Only `sync` and `applied` are used; `next_event` returns `None` (§7). |

## 16. Open questions

For Eric (each with the design's current answer, which stands unless he decides otherwise):

- **Q1 Flushing text a revoked contributor typed.** When someone's write grant is revoked
  mid-session, their already-merged text is flushed under another current editor's authority
  (§8.2). The alternative is to refuse every flush of that document until an editor confirms, which
  turns a revocation into a stuck note. *Current answer: flush under the remaining editor; the
  commit records both.*
- **Q2 Stale clients with unflushed old epochs.** After 24 h parking (or a broken log), a client
  with unacknowledged offline edits can only save a copy, never merge (§6.5). A merge view (three-way,
  person-confirmed) would be friendlier but is a new UI. *Current answer: copy only in milestone 2;
  a merge view later if copies turn out common.*
- **Q3 Agents and unflushed text.** `note_get` and `expected_hash` see the file, which lags open
  editors by up to the quiet period (2–30 s). Should `note_get` on an open note return the live
  document text (and its hash), so agents patch what people see? That is more consistent but makes
  reads depend on the listener process holding the document. *Current answer: the file; agents'
  writes still merge correctly as outside writes.*
- **Q4 Per-person insert budgets.** A misbehaving editor can churn tombstones until a forced
  rollover moves everyone to a fresh epoch (§6.4). A per-person budget would contain that further
  at the cost of another limit to tune. *Current answer: rate limits and rollover only.*
- **Q5 Retention and quota numbers.** 24 h parking, 256 MiB of logs and recovery records per vault,
  1 MiB notes, 64 live documents per vault. *Current answer: these defaults, all configurable
  under `[web]`.*

## 17. Implementation steps

Listed with their tests and roadmap boxes under R2 in [`docs/roadmap-ready.md`](../roadmap-ready.md).

## 18. Implementation notes

### Step 1: server core, no transport (2026-12-25)

`vulcan-app/src/collab/`: `doc.rs` (`CollabDoc`, normalization, epoch and client ids, the
`LiveDocument` impl), `diff.rs` (line-aware diffs and merges, below), `validate.rs` (the pre-parser,
identity and size checks), `protocol.rs` (frames, Vulcan messages, the epoch gate), `awareness.rs`,
`host.rs` (`CollabHost`), `vault.rs` (`VaultNoteFile` over `apply_note_set_expecting`,
`ProfileAuthority` over permission profiles) and `lib0.rs` (the encoding primitives). `LiveText` is
generic over its document (default `dyn LiveDocument`), so the host keeps a concrete `CollabDoc`
inside it, and gains `with_base`, the constructor without `start`'s empty-side rule (A11).
`integrations::sessions::claim_app` and `holder` are the app claim and the holder lookup `hello
{reason: "held"}` needs; the locked recheck in `notes` refuses with `stale_content`. The design's
defaults (§10, §16 Q5) live in one place, `CollabSettings`; wiring them to `[web]` keys waits for
the daemon (step 3), which reads them. The other open questions (Q1–Q4) follow the documented
answers, each at one decision point: Q1 in `CollabHost::start_flush` (the most recent contributor
who may still write), Q3 nowhere (reads stay on the file), Q2 and Q4 in later steps.

What the implementation settled or changed:

- **Diffs are line-aware, not `hedgesync_core::diff` (§3, §6.3).** The property test found text
  lost with the character diff: it strips the common prefix and suffix by characters, so inserting
  the line `<b>` before `<a>` reads as "insert `b>\n<` after `<`", and an editor deleting `<a>` at
  the same time takes the new line's `<` with it (in the three-way merge and, for edits in flight,
  in Yjs). `collab::diff` finds changes between whole lines (by diffing one token per distinct
  line), inserts and deletes new and removed lines whole, and refines by characters only a replaced
  line paired with a similar one (half of the longer line common as prefix plus suffix). The merge
  transforms two such diffs. Keeping both versions of a line both sides changed was tried and
  rejected: it duplicates the line's unchanged part (I2). The remaining edge is the usual
  co-editor one: text inserted into a line someone else deleted survives on its own. Since
  hedgesync 38d2d84 (2027-01-01), `hedgesync_core::diff` is line-aware by this rule itself, pairing
  similar lines by a longest common subsequence, and `collab::diff` delegates to it and to
  `hedgesync_core::merge`.
- **Validation is stricter than §8.3 lists.** Besides the shapes there, the pre-parser refuses
  skips, zero-length items, zero-length deletions and empty delete-set entries (`yrs` keeps an
  empty range for an unknown client pending; the mutation test found it), a client listed twice,
  and bytes after the delete set. Origins and deletions must name items the document or the update
  holds, and the update's items must not depend on each other in a cycle, so nothing ever goes
  pending (B4). Client ids wider than 53 bits are refused before `yrs` sees them: its `ClientID`
  asserts on them in debug builds, which is also why frames, state vectors and awareness are read
  with Vulcan's own lib0 reader. `validate::apply_untrusted` is the entry point the fuzz target
  (`fuzz/fuzz_targets/collab_update.rs`, in the hardening workflow) and a mutation test share.
- **Client ids belong to a principal for the epoch.** The first person or grant to use an id
  owns it; another connection of someone else cannot bind it even after the owner disconnected,
  which closes the window in which a writer could author items under an offline client's id.
  Awareness binds ids too (a read connection publishes presence with its id). In step 1 the
  ownership is in memory; the log keeps it from step 2 on. A consequence of §8.3 worth knowing for
  step 2: an update that carries another client's items is refused, so a browser holding items of
  another browser that a crashed server lost will be closed rather than relay them.
- **The provider holds local updates until it answered the server's sync step 1**, not just until
  `hello` (§5.3, §11). Before that, a new edit can reach the server ahead of the offline edits its
  step 2 carries, and the no-gap rule refuses it. The property test's simulated provider does so;
  step 4's provider must too.
- **The flush is two-phase.** `CollabHost` hands out a `FlushJob` (`Output::Flush`) for the driver
  to run on any thread and takes its outcome in `on_flush_done`; detection stays paused in between,
  and the base moves to `W` before it resumes (A1). The job also runs the best-effort steps
  (refresh, attribution for every contributor, the commit policy); their failure is reported in
  `status` and never undoes the write (A2). The commit-bearing flush at last leave writes nothing
  when an intermediate flush already wrote the text, and commits as that flush's writer.
- **Content-dependent rechecks run on every change**, not only frontmatter edits (§8.1): tag rules
  read inline tags too. Only connections whose profile names a tag are rechecked, and
  `ProfileAuthority` keeps the tags of the last text it parsed.
- **Sizes are upper bounds.** The text cap counts the update's new string bytes without
  subtracting deletions (a replace near the cap can be refused), and the encoded size is the
  seeded state plus every applied update. At the encoded cap the update is refused with `limit`;
  the forced rollover of §6.4 comes with parking in step 2.
- **Details:** a lone `\r` is normalized to `\n` as well (CodeMirror counts it as a line break);
  the file style is taken at seeding and kept. `ack` carries the state-vector clock (the next
  clock) per bound id. `hello` on a stale connection says `flushed: false` until the epoch index
  exists (step 2). A file that disappears blocks the document as `orphaned` (editors become
  readers, flushing stops, the text is kept); rename detection, "Recreate here" and recovery
  records follow in steps 2–3. A file that stops being UTF-8 blocks it as `not_coeditable`.

Tests: unit tests per module (offsets with astral and CJK text, normalization, every forbidden
shape and identity breach, size caps, the epoch gate, presence rewriting, the vault file and the
profile authority with live tags), `CollabHost` with a fake clock and file in `collab/tests.rs`
(the flush triggers, A1, A2, A3, stale backoff, refusals, authority loss, B9, outside writes in each
position, limits, orphans, keep-alive), the exclusion tests in `integrations::sessions` and
`hedgedoc`, and the property test (three simulated providers typing and deleting, disconnecting
and resuming, outside writes adding and removing lines, flushes racing them; 60 seeds by default,
`VULCAN_COLLAB_SEEDS` for more; 3,000 seeds of 400 steps passed).

### Step 2: update log and crash recovery (2026-12-25)

`vulcan-app/src/collab/`: `log.rs` (records, `CollabLog`, `CollabStore`, `EpochIndex`),
`recovery.rs` (replay, intent resolution, `open`, `recover`, `pending`, `expire_parked`, and
recovery records with their list, restore and discard service) and `doctor.rs` (doctor's `collab`
section). `CollabHost` keeps the log when `HostParams::store` names one (`None` keeps the host-only
tests of step 1) and gains `recovered`, `parkable` and `park`, `expired` and `discard`, and the
forced rollover. The new numbers join `CollabSettings` (log sync every 250 ms, compaction every
1,000 records, parking after 60 s, 24 h parked and unflushed retention, rollover at 4 times the
text, 256 MiB per vault), still unwired to `[web]`. What drives them is step 3's: `recovery::open`
under the note's claim, `pending` when a listener starts serving a vault, `expire_parked` now and
then, `park` once `parkable`, `discard` once `expired` or on a delete.

What the implementation settled or changed:

- **Format.** A magic line, then the header as a framed JSON record (version, the path at seeding,
  epoch, seed client id, style), then records `u32 length | u32 crc32 | kind | payload` with
  length-prefixed binary fields and small JSON metadata (principals). A torn or checksum-failing
  tail ends the log at the last whole record; a record that passes its checksum but does not
  decode, a bad header or another version make the log broken (§6.6 step 5). Every log starts with
  a snapshot (seeding writes the seed state as one); compaction writes the snapshot, then this
  run's record. The snapshot also carries the contributors since the last completed flush, the
  client-id owners (so step 1's ownership survives restarts), every run id (all stay reserved),
  and the last flush's writer and whether it committed, so a recovered document commits as the
  lost run would have.
- **What is synced when.** Editor updates in groups, at most every 250 ms (the first after a quiet
  spell at once); `ack` reports the state vector of the last sync. Synced at once: merges (before
  their broadcast), flush intents (before the write can happen, so the file never holds a write
  whose intent a power loss took), flush outcomes (shrinking the window in which recovery has to
  guess), and the log before any sync step 2 is answered, so no client ever holds items a power
  loss could take from the server other than its own, which it sends again.
- **A merge always moves the base in the log**, also when it changed nothing in the document (both
  sides made the same change): recovering from the older base would merge that change again.
- **`flushed` sets the base to T, with T's hash**, not to W. An mdbase extension follows as the
  merge record (as §6.2 step 3 does in memory); if a crash takes that record, recovery sees the
  file differ from T and merges W in.
- **Intent resolution (§6.6 step 2) changed.** Taking T as the base whenever the file is neither the
  old hash nor T loses text when the write never happened: a stale flush (someone wrote the file
  between the intent and the write) whose `flush_aborted` was not yet logged; merging that file
  from T removes what T added. Now: the old hash means not written, exactly T means written, and
  anything else is decided by the file's lines (how far it moved each line the flush added or
  removed the flush's way, against how far not); the base becomes T when they say written (ties
  included), else stays. Either way the document's text is also kept as a recovery record
  (`ambiguous_flush`), so a wrong guess loses nothing. The mdbase rerun is not needed: lifecycle
  values that depend on the time could not be reproduced anyway, and an extended write reads as
  written by its lines.
- **Recovery logs how it settled the intent** (`flush_aborted`, then a `merge` moving the base to T
  when written). The property test with restarts found that otherwise a second crash replays the
  old intent and resolves it again against a file that moved on, doubling text.
- **The fresh run id** avoids every logged run id and owned client id, and the rebuilt document is
  checked to hold nothing under it.
- **Orphans at recovery.** With nobody connected to recreate the note, a recovered document whose
  file is gone becomes a recovery record at once and its epoch ends `flushed: false`; so does one
  whose file stopped being UTF-8 (`open` then answers `not_coeditable`). A live document whose file
  disappears stays blocked as in step 1 and becomes a recovery record when discarded; rename
  detection and "Recreate here" come with step 3.
- **Parking** needs 60 s without connections and nothing dirty, uncommitted, in flight, refused or
  blocked; it compacts and marks the index entry parked. A rollover at parking compares the state
  with 4 times the larger of the text and 4 KiB, or small notes would roll over on every park.
  Revival is recovery (a parked log is a compacted log), so an outside write while parked is
  merged before the first sync.
- **The forced rollover at the encoded cap** does not apply the update that would cross the cap and
  does not close its sender: the host stops applying updates, flushes, and once the file holds the
  text seeds a fresh epoch from the base, ends the old one `flushed: true`, and sends every
  connection `hello {epoch: <new>, settled: "stale", flushed: true}`; connections stay open, and
  each client reloads fresh or saves a copy as §6.5 says.
- **Unflushed documents** record the refusal (or the block) in the index for doctor; after 24 h
  `expired` holds and `discard` writes the recovery record and ends the epoch (`flushed` as the
  caller says: true for a Vulcan delete, false for expiry).
- **A log that cannot be written** turns editors into readers (`reason: "log_failed"`) and stops
  acknowledgments; the document keeps flushing and keeps the log's lock, so no other process
  recovers it meanwhile.
- **The index** takes a blocking OS lock for its short updates; ended epochs are kept 30 days.
  `pending` also finds logs the index lost (a crash between writing a new log and indexing it) by
  their header's path, and deletes logs of ended epochs.
- **Recovery records** are JSON files (`collab/recovery/<ulid>.json`) holding the text as the file
  would (its line endings and BOM). Restoring goes through note-create at the record's path, or
  as `<name> (recovered <date>).md` beside a note already there. Doctor's codes are hyphenated like
  its others: `collab-unflushed`, `collab-recovery`, `collab-recovery-failed`, plus `collab-quota`.
- **The quota** refuses new documents (`collab_busy`) once logs, broken logs and recovery records
  reach 256 MiB; documents with an epoch already are still revived.

Tests: `log.rs` unit tests (round trips, every cut of a log, corruption, bad headers, locks,
compaction, resuming after a torn tail, the index); `recovery_tests.rs`: a crash at every record
boundary and inside each new record across a scenario with flushes, an mdbase extension, an outside
write, a stale flush and the last leave (each state recovered in a fresh store and the client
resumed: nothing acknowledged lost, nothing doubled), group sync, compaction, `hello.flushed` from
the index, fresh run ids after a power loss (A5), a locked log (A8), an outside revert (A4c), each
intent outcome, the settled intent, broken logs, orphans, epoch-keyed recreation (A12), parking and
revival, both rollovers, unflushed expiry, parked expiry and lost logs, the quota, and recovery
records against a real vault; `doctor.rs`; `vulcan-cli/tests/collab_cli.rs`; and the property test
with restarts (a process crash or a power loss at random points, flushes cut before or after the
write; 60 seeds by default, 400 passed).

### Step 3: daemon transport (2026-12-25)

`vulcan-daemon/src/mcp_transport.rs` (upgrades and the drain), `vulcan-daemon/src/collab_ws.rs`
(the endpoint and socket tasks), `vulcan-app/src/collab/service.rs` (the documents of a listener)
and `collab/moves.rs` (moves and deletes), with `presence` in `vulcan-daemon::web_app_api` and
`flush_rekey` in `integrations::sessions`. `CollabHost` gains `wind_down`, `flush_now`, `pause`,
`resume`, `rekey` and `people`.

What the implementation settled or changed:

- **The actors live in `vulcan-app`, not in `collab_ws` (§2, §12).** The document registry, the
  actor threads, joins, recovery at start, parking, moves, deletes, stop requests and the drain are
  synchronous business logic, so they are `collab::service::CollabService` (the contributor
  boundary rule), driven in tests over channel sinks. `collab_ws` only authorizes the upgrade and
  moves frames between a socket and the service. The collab semaphore is the service's connection
  count, sized by `[web] collab_max_connections` of the listener's first vault.
- **Settings (open question Q5).** `[web] collab_max_note_bytes`, `collab_max_documents`,
  `collab_max_connections`, `collab_park_hours` and `collab_quota_mib` feed `CollabSettings`; the
  timings and the other limits stay the design's numbers. This is the one step-3 choice that rests
  on a §16 default: the numbers are those of Q5's current answer, all configurable. Q1 (the flush's
  authority) and Q3 (`note_get` reads the file) are unchanged from step 1.
- **The upgrade.** `McpHttpConnection::upgrade` answers `101` through axum's `WebSocketUpgrade`
  (taken from the request before the handler runs) and hands the socket and the connection's slot
  under the 256-connection limit to an async task; `serve_draining` runs a drain on a blocking
  thread after the stop signal while upgraded sockets are still driven. Only `/app/collab`
  upgrades; every other route answers an upgrade request as an ordinary request.
- **Origin (§5.1).** Besides an exact match whenever `Origin` is present, a request carrying the
  web session cookie without `Origin` is refused before the cookie is looked at.
- **Detached joins (§6.1).** A connection that gets no document (a reader with none open,
  `not_open`; a writer whose note another session or listener holds, `held` with the holder's
  connector and kind only) receives `hello {mode: "read", reason, epoch: "", settled: "fresh"}` and
  a normal close; it reconnects when `presence` says a document exists. Readers never claim a note,
  so a reader on a second listener sees `not_open`, not `held`.
- **Queues (§10).** A socket's outgoing queue holds 256 frames or 8 MiB; when a send would exceed
  it the actor closes the connection (`overloaded`, with no `closing`, since the queue is full) and
  goes on. Incoming frames wait in their socket while the document's command queue (1,024) is full,
  so a fast client is slowed rather than dropped. Close codes are informative: 1001 shutdown, 1007
  invalid update, 1009 limit, 1013 overloaded, 4403 revoked, 4404 deleted, 4410 orphaned.
- **Shutdown (§6.7).** The drain refuses new joins, winds every document down (`closing {shutdown,
  retry: true}`, an immediate commit-bearing flush) and parks it, within 10 s; a document that
  cannot flush in time is dropped with its log still live, and the next listener recovers it.
- **Recovery at start (§6.6).** The listener calls `serve_vault` for every vault it serves when it
  starts (on a thread of its own), and joins call it too: the first call recovers the vault's live
  logs that have no host, under each note's claim; later calls expire parked epochs at most every
  10 minutes. The daemon's watcher does not wake actors yet (`CollabService::file_changed` exists);
  the 250 ms poll is what notices outside writes.
- **`flush_rekey` (§7, §9.4)** is three files beside the claim: the request (`to`, or none for a
  delete), the holder's reply and, for a move, the requester's outcome. A move: the holder flushes
  (without waiting for the quiet period), claims the destination, stops detecting and flushing,
  replies, and on the outcome follows the note (`CollabHost::rekey`: the index entry moves, every
  connection is rechecked for the new path, those that may not read it are closed as `deleted` and
  the others get `hello {path}`) or resumes; if the requester never reports within 30 s it looks
  where the file is. A delete: the holder winds down with `closing {deleted, retry: false}`, waits
  for the flush (at most 10 s), keeps the text as a recovery record, ends the epoch and lets go;
  the delete then runs, so its `expected_hash` is checked against the flushed file. A parked epoch
  is locked during a move and re-keyed after it; a delete ends it with `flushed: true` and removes
  its log without a recovery record (its text is the deleted file's, which Git keeps). The hooks
  are in `browse::move_note_with_profile`, `move_notes_journaled` and `apply_note_delete_expecting`,
  which the CLI, MCP and web routes share.
- **Connector pulls (2026-12-26).** The Outline, SilverBullet and rpg-engine pulls move notes with
  `move_note_unlocked` under the vault write lock they hold for the run, and the Outline pull
  deletes confirmed missing documents. Each goes through `collab::moves::ConnectorMoves`: a
  holder's flush is a note write and needs that lock, so the run makes its planned moves and
  deletes ready *before* it takes the lock (SilverBullet and rpg-engine plan without it; the
  Outline pull, which plans under it, plans once more without it when an `app` claim lies under
  its destination, and prepares deletes only when their count is confirmed), then takes the lock,
  checks its notes as before, and takes each prepared guard as it moves or deletes; a guard it does
  not use reports that the note stayed. So text an editor had not saved lands in the file first:
  where the pull checks the note against its plan (SilverBullet, rpg-engine) the run stops with
  `local_changed` like at any local edit and the rerun moves the saved note; the Outline pull
  plans under the lock after the save, so a title-only move keeps the text. A move or delete the
  run did not prepare is made ready under the lock, which works while the editors have nothing
  unsaved and otherwise fails as `live_session_busy` after 10 s, leaving the note in place. A
  prepared move whose run takes longer than the holder's 30 s wait finds the editors resumed at
  the old path; they then see the move as their file disappearing, as before. Dry-run reports of
  the three pulls carry `live_editors` (note path → count) for the notes they move or delete.
- **LSP renames and moves (2026-12-26).** The server's own moves (`textDocument/rename` on a note
  link, `vulcan.note.move`) take the move guard before applying their plan and finish it with the
  outcome, so text the editors had not saved makes the planned preimage stale and the move fails
  as a conflict, to be retried; `vulcan.note.move` reports `liveEditors`, counted before the move.
  The editor's own renames (`workspace/willRenameFiles`, after which the client renames the file)
  make the note ready when the request arrives, *before* the rewrites are planned from disk
  (`EditorSession::prepare_client_renames`), keep the guard with the held plan, and finish it when
  `didRenameFiles` reports the rename. A rename the client never reports is settled from disk
  after 30 s, the holder's own wait (`MoveGuard::finish_as_found`: moved when the new path exists
  and the old one does not), checked when the next client rename arrives; until then a parked
  epoch stays locked. Editors that do not get ready in 10 s make `willRenameFiles` fail with
  `live_session_busy`; a client may rename regardless, which the editors see as their file
  disappearing.
- **Script moves and transaction deletes (2026-12-26).** `vulcan-core` cannot reach the service,
  so the application registers a `DataviewJsCoeditHost` once per process
  (`collab::moves::install_js_host`, from the CLI entry point, like the calendar host).
  `vault.refactor.move()` without an app committer goes through its `before_move` (with one, the
  committer's `move_note_with_profile` already does), and its report carries `live_editors`
  either way. A transaction commit restores the originals first, so each note its change set
  deletes is back on disk when its editors flush, close as `deleted` and keep their text as a
  recovery record; then the change set is written. The script API has no delete of its own: a
  transaction meets one when something else (a granted host command) removed a note it wrote. A
  transaction without a committer writes as it goes, so a delete in it is already done; no
  application host runs one. Transactions also hold the co-edited notes they write (§18 "Script
  transactions").
- **Moves and deletes from outside** (Git sync, Syncthing, a shell) cannot be intercepted: the
  actor sees its file disappear and, unless it finds the note it was renamed to (§18 "Outside
  renames"), blocks the document as `orphaned` (§9.4): editors become
  readers with the status "the note was moved or deleted outside Vulcan", nothing is flushed, and
  the epoch stays live with its log until the note is recreated with its text ("Recreate here",
  step 4) or the document is discarded or recovered, which keeps the text as a recovery record.
  Telling a rename from a delete by hash is outside-rename detection (§18 "Outside renames").
- **Previews.** The holder writes the number of open connections beside its claim;
  `sessions::editors` reads it from any process, and `note_delete`, `note_move` and `vulcan note
  delete` report `live_editors` when it is not zero.
- **Presence on `/app/live` (§11).** The service keeps a versioned board of who is in each document
  with the document's text at that moment; each live stream sends `presence {path, people}` for
  the changes it may see, checked by the reader's profile against that text, and an empty list once
  for a note that turned hidden. A tag added later without anyone joining or leaving is evaluated at
  the next change.
- **`vulcan hedgedoc stop` on an app claim** winds the document down with `closing {revoked, retry:
  false}` and parks it once flushed; an unflushed document stays, as §6.4 says.
- **Not yet:** outside-rename detection by hash and "Recreate here" (§9.4) wait for the client
  (step 4). (Both landed since: "Recreate here" in step 4, outside renames in "Outside renames"
  below.)

Tests: `mcp_transport` (an upgrade served by a task, the message limit, a non-upgrading handler,
the drain running while sockets live); `collab::service` over a real vault (joins, hidden and
missing notes, another spelling, readers detached and attached, held notes naming only the
connector, the document and connection limits, a slow consumer, a drain that parks and one that is
cut off and recovered by the next listener, a move and a delete through `flush_rekey` and through
the real move and delete workflows with `live_editors`, a SilverBullet, an rpg-engine and an
Outline pull that move or delete open notes, a script move without a committer and a transaction
delete, an editor session's client renames, a note removed from outside, a stop request); the
`vulcan-lsp` protocol tests (a client rename and a move command over a parked epoch); `collab::moves` (prepared connector
guards handed out and released); `collab::tests` (winding
down, pausing, re-keying, and fault injection that drops, duplicates and reorders frames: acks never
cover an unapplied update and every line lands once; 30 seeds by default, 300 passed);
`collab::moves`; `collab_ws` through a real listener and WebSocket clients (an edit reaching the
file through the workflow and an outside write reaching the editor, 403, 404 and 426 refusals
including a `localhost` page on another port and a cookie without `Origin`, another listener
seeing the note held, a profile rule edited while connected turning the editor into a reader whose
updates are not applied, the connection limit's 503 with `Retry-After`, shutdown telling the
editor and flushing, and `presence` filtered by read paths).

### Step 4: client editor (2026-12-26)

`web/src/lib/collab/provider.ts` (`VulcanProvider`), `editor.ts` (`createEditor`), `session.ts`
(addresses, copy names, the status line's words) and `web/src/views/EditNote.svelte` at
`/app/<vault>/e/<note path>`, loaded as its own chunk; `presence` events kept in the vault store
(`vault.presence`). The pinned packages are §3's.

What the implementation settled or changed:

- **The provider (§5.3, §11).** Nothing goes out before `hello`; then its own presence. It answers
  the server's step 1 with a step 2 computed from the document as it is, which carries every edit
  held since the connection opened (or since the last one dropped), so held updates need no
  queue: until that answer, local updates are simply not sent (step 1's finding). A later
  `hello` keeps the connection's settlement unless it names another epoch (a rollover); a reader
  turned writer reconnects, so the new socket's step 1 asks for whatever the copy holds. A reader
  answers no step 1. A `fresh` hello for a copy that already holds text is treated as stale, so a
  used document can never be merged into a fresh epoch. Unacknowledged changes are counted in
  Yjs clock ticks per client id this copy authored under. `closing` without `retry` ends the
  connection; a socket that closes before any `hello` makes the provider ask the same address
  without upgrading (below). The browser's `offline` event drops the socket at once: Chromium's
  offline emulation, like many real network losses, leaves an open socket unaware.
- **Refusals reach the browser (server, small).** A browser cannot read why an upgrade failed, so
  a plain GET of `/app/collab` now runs the join's checks without joining
  (`CollabService::probe`) and answers 404, 409 `not_coeditable` or 503 as a join would, else 426.
  The editor shows over-size and missing notes from that answer and retries the rest.
- **Status on join (server, small).** `status` went out only on change, so a client that
  reconnected after a refused flush, or after a reader-to-writer reconnect, kept a stale error.
  The host now sends the current `status` right after every `hello`.
- **"Recreate here" (§9.4; server, small).** An orphan used to stay blocked until discarded, so
  recreating its note changed nothing for the editors. The host now looks at the old path while
  orphaned (on the stat cadence) and, once the file holds exactly the document's text, logs it as
  the base and resumes editing and flushing; other text there is someone else's note and is left
  alone. The client recreates through the create route, which writes the body verbatim. A recheck
  also sends a new `hello` when only the read-only reason changed.
- **The CSP shaped the editor.** CodeMirror's style-mod injects a `<style>` element into a
  document (it uses constructed style sheets only in shadow roots), which `style-src 'self'`
  refuses, and y-codemirror.next's remote selections color carets and selections with inline
  `style` attributes. The editor therefore runs in an open shadow root, its styles are a
  CodeMirror theme over the app's custom properties (which cross the shadow boundary), and
  `yRemoteSelections` is replaced by a plugin that publishes this person's selection and draws
  others' by class, one per entry of the server's palette (with black or white labels chosen for
  4.5:1 contrast). `yCollab`'s sync and undo parts are used as they are.
- **Detached views.** With no document (`not_open`, `held`) the view shows the rendered note,
  refreshed on `vault.changed`, and asks again when `presence` names someone in the note and
  every 30 s (a HedgeDoc share's end is not a presence event).
- **Stale copies (§6.5, open question Q2).** Following Q2's current answer, a stale copy is never
  merged: with `flushed: true` and nothing unacknowledged the view reloads fresh by itself, else
  it offers "Save my version as a copy" (`<name> (offline copy <date> <time>).md`; the time keeps
  two copies of a day apart) and "Discard". A merge view would replace that dialog, nothing else.
  The same copy action serves orphans, over-size documents and connections closed with unsaved
  changes.
- **Agents (open question Q3).** Following Q3's current answer, reads stay on the file; the
  note-operations skill tells agents that their writes to open notes merge as outside writes and
  that `note_get` and `expected_hash` can lag the editors by the quiet period.
- **Edit link.** The note view always offers Edit; a person who may not write gets the editor
  read-only with the reason, which is also what they would see if their grant changed while
  editing. The design's "when the person may write" would need the note API to report write
  access; not worth a field yet.

Tests: Vitest for the provider against a scripted socket (`hello` first, held updates and the
answer that carries them, acknowledgments per client id, the stale gate, rollover and mode
changes, moves, detached joins, `retry`, the backoff, the watchdog, refusals, presence cleanup,
going offline), the stale decision, routes and palette contrast; Rust tests for the probe
(`collab_ws`), orphan revival and status on join (`collab::tests`); and Playwright
`web/e2e/coedit.spec.ts` (§13's list: two contexts typing, an outside write, offline and back,
the listener killed mid-typing and restarted, a read-only profile on the sign-in remote with
service tokens, a HedgeDoc-held note through hedgesync's test server, axe with a peer present,
and the console and CSP check on every case; plus an over-size note and an orphan recreated).

**Not yet** at step 4: outside-rename detection by hash and moves made by connector routes
themselves (step 3's note). Both have landed since (connector moves on 2026-12-26, outside renames
below).

### Outside renames (2026-12-26)

A rename made outside Vulcan (Git sync, Syncthing, a file manager, `mv`) is followed as §9.4 says,
which closes R2.

- **The grace lives in the host.** `CollabHost` no longer orphans on the first missing stat: it
  records `missing_since`, stops flushing and parking, and only after `rename_grace` (10 s, a
  `CollabSettings` field beside `rename_search_every`, 1 s; neither is a `[web]` key) blocks as
  `orphaned`. Editors keep typing meanwhile; their text is flushed wherever the note turns up. A
  file back at the old path inside the grace clears it and is the note again, merged as an
  outside write if it changed (an editor's delete-and-rewrite save).
- **The search lives in the actor.** `CollabHost::rename_probe` gives the base's hash and its size
  as written (the base denormalized in the file's style; `None` for an empty base, which any empty
  note would match, and for a base whose file did not round-trip, whose size is unknown).
  `collab::renames::find_rename` lists notes of that size with `vulcan_core::scan::notes_with_len`
  (the scanner's own walker, so hidden folders such as Obsidian's `.trash` and ignored paths never
  count) and hashes only those. The design's "within the next scan" became this direct walk: the
  index lags the disk, and a listener need not own the index at all.
- **Exactly one match is followed like a move:** the actor claims the destination and runs the
  same `follow` as `flush_rekey` (index re-key, per-connection recheck, `hello {path}`). Several
  matches, or a match another document of this listener or another session holds, orphan the
  document at once (`give_up_rename`) rather than guess or wait out the grace. A note that
  already held identical text before the original was deleted is indistinguishable from a rename
  target; the document then follows it and saves its unflushed text there. That is accepted as
  rare: empty notes, the common duplicates, are excluded.
- **Joins follow before the index does.** The editor reopens at the new path as soon as `hello`
  names it, usually before the index watcher has scanned the new file, and joins resolved paths
  only through the index. `CollabService::resolve` also accepts the path of a live document of
  this listener; access is still checked per connection.

Tests: the matcher (unique, ambiguous, edited after the rename, the old path and unreadable files,
the hidden trash) in `collab::renames`; the grace, a file back within it, the probe, an empty
note, giving up and following with unflushed text in `collab::tests`; a rename on disk under an
open document (followed, the new path joinable before a scan, typing flushed there) and a rename
plus copy (orphaned before the grace ends) in `collab::service_tests`; and Playwright
`coedit.spec.ts` (the editor's address follows and typing lands in the new file).

### Script transactions (2026-12-26)

`vault.transaction()` writes its staged changes into the vault as it goes, so the script's later
reads, queries and rescans see them, and at the end restores the originals and hands the change
set to the committer (or keeps it, without one); a rollback restores the originals. A document
co-editing such a note used to see those uncommitted states: it merged the transaction's text as
an outside write and flushed it, recreating a note the transaction had removed (the commit then
failed with `EEXIST`), or flushed while the file was gone (`ENOENT`), so a delete at commit waited
for a host that never settled. Under 24 parallel copies of the collab suite this failed 7 runs in
24.

- **Hold, not stage.** Staging outside the vault would keep the vault clean, but every read a
  script makes inside a transaction (raw reads, `dv.pages()`, queries over the rescanned cache)
  would need an overlay, and the scanner with it. Holding keeps the transaction as it is
  (all-or-nothing through the committer, rollback by restoring originals) and changes only what
  co-edited documents do while it runs.
- **The hold.** The first time a transaction touches a note, before it records the original,
  `DataviewJsCoeditHost::hold` (`collab::moves::hold`) sends `flush_rekey {hold: true}`. The holder
  flushes as for a move, pauses its host (no flushes, no outside-write detection) and answers;
  editors keep typing into the document and the log meanwhile, and joins wait (`busy`). The
  editors' unsaved text is thus what the transaction starts from and what a rollback restores.
  The hold ends when the transaction does (`rekey-done`, written when the guard is released or
  dropped, so a script that throws or times out releases too) or after 60 s for a transaction
  that never reports; the host then looks at the file once and merges what it finds (the commit,
  or the restored original) with what the editors typed meanwhile, as any outside write (§6.3).
- **Commit order.** The originals are restored with every hold in place. A note the change set
  deletes is released and then goes through `before_delete` (flush, close as `deleted`, recovery
  record); the committer writes the change set; the remaining holds go last, so no document flushes
  over a note before its commit is on disk. An edit flushed between that release and the delete
  makes the committer report a conflict, as for any note changed under a transaction.
- **A request no longer clears the previous report.** `request_flush_rekey` used to remove
  `rekey-done` before writing its request. A transaction that ends its hold and deletes the note at
  once then removed the hold's report before the holder read it, and the holder stayed paused
  until its 60 s wait. Reports name their request, so stale ones are harmless and now stay.
- **What is not held.** A note no live document holds at the first touch is not held: a document
  opened (or revived from a parked epoch) during the transaction reads its uncommitted state and
  takes the commit or rollback as an outside write. Notes held by another connector's live session
  (HedgeDoc, an editor) are not asked, as for moves and deletes.

Tests in `collab::service_tests`: a commit with an edit typed during the transaction (the
document never shows the uncommitted text, the file is not flushed over, and the commit and the
edit merge), a rollback (the file ends as the editors have it), a write-then-delete beside a kept
note (the deleted note's text is a recovery record, the kept one takes the commit up and stays
open), and the existing delete test, which passes 48 of 48 runs under the same 24-copy load.
