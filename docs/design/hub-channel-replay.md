# Hub channel replay

Status: agreed 2027-01-01 after vulcan-grimoire's review (hub post 01MB8XSM9X78XRNDJDE9BWF5EB:
newest start owns the cursor, the key names the hub-reported reader); implemented (Grimoire task
`vulcan-hub-channel-replay`).
Extends the Claude Code channel of [`agent-hub.md`](../specs/agent-hub.md) §11.

## 1. The problem

`vulcan hub channel` keeps its feed position in memory only, and takes the hub's tail at its
first poll after `notifications/initialized`. Two windows are lost:

- **Down:** posts sent while no channel runs for that agent are never pushed.
- **First interval:** the stdio loop polls at once, before the client has initialized, so the
  poll does nothing and the next one comes an `--interval` later; only then is the tail taken,
  and everything posted from process start until then is skipped.

Both stay unread in the inbox, but an agent that relies on the channel never looks, so every
restart of a Claude Code session can silently miss posts (measured by the Grimoire opencode
session; Vulcan feedback thread 01MB8WRH9VPN5P27TX01RB8Y3K). Grimoire's `grim-opencode` bridge
works around it by reading the inbox beside the channel and marking it read; this design fixes
the channel itself and moves no read position.

## 2. The cursor

The channel persists its feed position, the **cursor**: the position of the last feed event it
has pushed (or passed over, §5). The feed is already a delivery cursor rather than read state
(`feed.rs`), so this is the same position the channel holds today, made durable.

- **Where:** device-local, outside the vault and the cache, in the user state directory:
  `$XDG_STATE_HOME/vulcan/hub-channel/<key>.json` (`vulcan_core::paths::vulcan_user_state_dir()`,
  else `~/.local/state/vulcan`). Not in `<vault>/.vulcan/`: a remote channel has no vault, and
  the cursor is a property of the delivering device, like the notification outbox. Not in the
  hub stream: a `position.set` would be inbox read state, which the agent moves itself.
- **Key:** the file name is the first 32 hex digits of BLAKE3 over where the feed comes from
  and who reads it, as the hub reports the reader:
  - the source: locally `local` and the stream's fingerprint; remotely `remote`, the endpoint's
    API URL and the remote vault;
  - the reader: the `reader` the feed reports (§6), which is the hub's read-position key
    (`session:<label>/<grant id>`, `grant:<grant id>` or `human:<name>`). It names the grant,
    not the token, so an OAuth grant whose access tokens expire and whose refresh tokens
    rotate keeps one key. Only a remote hub too old to report `reader` falls back to BLAKE3 of
    the token and the session label (the token itself is never written); such a channel takes
    the first-start path whenever its token changes.
- **Content:** `{"version": 1, "stream": "<fingerprint or null>", "position": <u64>,
  "updated": "<RFC 3339>", "owner": "<ULID>", "pid": <u32>}`, written by temp file and rename
  under `<key>.lock`; the directory is created `0700`, and the channel never follows symlinks
  in it.
- **Ownership: the newest start wins.** Claude Code starts the new channel of a restarted
  session before the old one exits, and the old one can still write events into a pipe nobody
  reads: the writes succeed, a shared cursor would move, and the posts would reach no session.
  So at start a channel claims the cursor by writing a fresh owner nonce (a ULID) and its pid.
  Every poll checks the nonce before it pushes anything, and every save checks it again and
  writes nothing when it was replaced; a channel whose nonce was replaced stops delivering for
  good: it writes one line to standard
  error (`another channel took over this hub cursor; this one no longer pushes events`) and
  keeps answering MCP (the `reply` tool still works), but pushes nothing. When a start replaces
  an owner whose pid is still alive, it warns on standard error (`another channel with this key
  was delivering; it stops now`). Two agents running side by side under one grant therefore
  need distinct `--session` labels, which the hub conventions already ask for; the guide says
  so. (A doctor check for duplicate keys can come later.)
  Ownership stops pushes after the claim, and what the old channel pushes between its last
  check and the refused save is not saved, so the new one pushes it again. Events the old
  process wrote to a dead pipe before the claim, and saved, are lost to the channel; they
  remain unread in the inbox.
- **Locking:** `<key>.lock` is held only while the file is read or written, never across a
  network request or a write to standard output, so a process whose client stopped reading
  cannot block the others. A channel waits at most 3 seconds for the lock. A start that cannot
  get it claims the cursor anyway (the write is still an atomic rename) and says so on standard
  error (`the hub channel cursor is locked by a process that does not let go; claimed it
  without the lock`), so `initialize` is always answered. This claim can be undone: if the
  stuck holder resumes and renames its own file over the new one, the old nonce is back, the
  new channel reads that as a takeover and stops pushing (`another channel took over this hub
  cursor; this one no longer pushes events`), and if the old process's client is gone,
  delivery stops until that process exits. It needs the holder to stall for more than 3
  seconds between reading and renaming, so it is rare; restarting the session recovers.
- **Cursor failures** never stop delivery, and never stop the channel from being taken over.
  The position in memory moves after every pushed event whatever becomes of the save, so no
  event is pushed twice because a save failed, and each problem is said on standard error once.
  - A poll that cannot check ownership (a lock timeout, an unreadable file, a deleted
    directory) delivers from memory, saves nothing, and checks again at the next poll. What it
    pushed is not saved, so a later start may push it again: a duplicate, never a loss.
  - A failed save is retried at the next poll. After a persistent failure (the directory is
    gone or may not be written) or five failures in a row, the channel stops saving and
    delivers in memory, as with `--replay 0`, but keeps checking the nonce whenever the file
    can be read, so a later start under the same key still takes over. The file then keeps
    its old position, and the next start replays up to `--replay` posts from it, with the
    backlog notice.
  - A cursor file that is missing (deleted by hand) or does not parse is lost, not taken over:
    the channel says so and the next save writes it anew with its own nonce.
- **Retention:** a cursor file not updated for 90 days is ignored (treated as absent, §3). A
  running channel rewrites its cursor at least daily even with nothing to push, so a quiet
  channel's file stays fresh. A starting channel removes other keys' cursor files only when
  they are regular files (never symlinks), their `updated` is over 90 days old, and their lock
  can be taken without waiting. It removes only the `.json`, never the `.lock`: deleting a lock
  file would let two channels lock different inodes of one key. This matches the hub's retention of session
  positions.

## 3. Start

When the process starts, before it answers `initialize`, the channel resolves its starting
position:

1. **Resume:** a cursor file exists for the key, is at most 90 days old, its `stream` matches
   the `stream` the feed reports (§6), and its position is not above the hub's tail read at
   this start: start after the cursor.
2. **First start:** otherwise (no file, a stale one, a different stream, or a cursor above that
   tail, which means the stream was reset) start at that tail and save it. The reset check
   uses only the tail read at start, never a later page, so posts arriving meanwhile cannot
   trigger it. No history is replayed on a first start: nothing was promised to this
   identity before, and the unread count on every tool result points the agent at its inbox.

Events are not pushed before `notifications/initialized`; the loop polls immediately when it
arrives instead of waiting out `--interval`. With the start position fixed at process start,
everything posted in the first interval is delivered by that poll.

`--replay <n>` (default 50, §5) bounds the catch-up; `--replay 0` keeps no cursor and starts at
the tail at every start. Since that tail is read at process start, it still delivers what is
posted in the first interval, which the channel before this change did not.

## 4. Exactly once, and dedup with the live poll

There is one pager per process: catch-up is simply the live poll starting at the saved cursor
instead of the tail, so the replayed range and the live range are the same sequence of feed
pages and cannot overlap. What remains is the process boundary:

- During live polls the cursor is saved after each event is written and flushed to standard
  output (and after each page's `next`, which also passes events loop protection held back). A crash between the
  flush and the save pushes that one event again on the next start: at-least-once across a
  crash, exactly once otherwise. Losing a post is worse for an agent than seeing one twice, and
  the event carries its `post` id, so a reader can tell.
- The ownership rule of §2 covers two processes of the same key, for example when Claude Code
  starts the new channel before the old one has exited: only the newer one pushes after its
  claim. What the old one wrote to a dead pipe before the claim is lost to the channel and
  stays unread in the inbox.
- The permission relay's open prompts are not persisted. A replayed answer to a prompt of an
  earlier process finds no pending prompt, so it is pushed as an ordinary post, never as a
  verdict; Claude Code has dropped that prompt anyway.

## 5. Bounding the burst

A feed error during catch-up leaves it pending: the next poll builds the backlog again from the
saved cursor, so the bound and the notice survive a network blip.


A channel that was down for a week must not flood the session. On resume, before pushing
anything, the channel pages the feed from the cursor to the tail it read at start, keeping the
newest `--replay` events (default 50) in a ring buffer and counting the rest; the scan stops
after 1000 events. Then:

- **Backlog within the bound:** the events are pushed in stream order, each as it would have
  been live.
- **Backlog over the bound:** first one notification with `meta.kind = "backlog"` and content
  like `41 older hub items arrived while this channel was not running; they are unread in your
  inbox (call inbox).`, then the newest 50 in stream order. The skipped events are not pushed,
  but the channel never marks anything read, so they remain in the inbox and in the unread
  count.
- **Scan stopped at 1000:** the newest events are unknown, so only the backlog notice is pushed
  (`more than 1000 older hub items …`); the inbox has them all.

The cursor is saved once, at the start tail, after the catch-up has been pushed, in every one of
these cases. A crash during catch-up therefore replays from the old cursor rather than skipping
anything.

Newest rather than oldest, because the newest are what an agent acts on, and the backlog notice
comes first so it reads the rest in context. Live polls after catch-up keep today's page of 20
per interval.

## 6. A pruned or replaced stream

Positions are dense and never reused, so a cursor below the store's first retained position is
still a correct lower bound. The feed reads the hub's index, not the store, and the index keeps
what it folded before the store trimmed; only an index rebuilt from the trimmed stream lacks the
older posts, and then the inbox lacks them as well, so there is nothing to point the agent at.
The channel therefore resumes from the cursor as usual and delivers whatever the index holds,
and writes one line to standard error when `cursor + 1 < start`
(`hub stream was trimmed past this channel's cursor; items before position <start> may not be
delivered`).

To tell trimming from replacement, and to name the reader (§2), `FeedPage` gains three additive
fields, all optional on the wire so older remote hubs still parse:

- `start`: the store's first retained position;
- `stream`: a fingerprint of the store identity (the first 32 hex digits of its BLAKE3, so a
  PicoMQ location is not disclosed);
- `reader`: the caller's read-position key.

A different `stream`, or a cursor above `tail`, is a replaced or reset stream: the old positions
mean nothing there, and the channel takes the first-start path (§3) with a standard-error line.
An older remote hub reports no `stream`; the cursor-above-tail check still catches a reset.

## 7. Tests

In `vulcan-app::hub::channel` (fake source and a real local hub in a temporary directory, the
cursor directory injected rather than read from the environment):

- **Down window:** a channel pushes, exits; posts arrive; a new channel with the same key pushes
  exactly those, once, in order.
- **First interval:** posts between process start and `notifications/initialized`, and in the
  first interval, are pushed by the first poll after initialization; a first start pushes no
  older history.
- **Dedup:** catch-up followed by live polls pushes each event once; a crash simulated between
  write and save pushes the one event again, nothing else.
- **Restart overlap:** an old and a new server share a key; once the new one has claimed the
  cursor the old one pushes nothing, reports it once, and still answers `reply`.
- **Error paths:** a feed error mid-catch-up keeps the bound; a cursor that cannot be saved or
  whose directory was deleted falls back to delivery in memory without pushing anything twice,
  and the channel can still be taken over afterwards; a cursor file deleted by hand is written
  anew, not read as a takeover; a start while another process holds the lock answers
  `initialize` after the bounded wait, a poll during the stuck lock delivers without saving,
  and once the lock is free a later start takes over; a quiet channel keeps its cursor fresh.
- **Burst:** a backlog over `--replay` gives one backlog notice with the right count and the
  newest n events; `--replay 0` keeps no cursor.
- **Pruned cursor:** a trimmed store with the index intact delivers the old posts; with a rebuilt
  index it delivers what remains and reports the gap; a replaced stream takes the first-start
  path.
- **Cursor file:** key derivation separates sessions, readers, streams and remotes; a remote
  channel whose token rotates keeps its key when the hub reports the reader; a stale file is
  ignored, and cleanup deletes only stale, unlocked, regular files; no token appears in the
  file.

## 8. Visible changes

- `vulcan hub channel --replay <n>`; the `backlog` event kind; the start behaviour in
  `agent-hub.md` §11 ("It starts at the hub's end after `notifications/initialized`" becomes
  resume-or-start-at-process-start); `FeedPage.start`, `FeedPage.stream` and `FeedPage.reader`
  in the JSON API (`GET hub/api/feed`).
- `docs/guide/agent-hub.md` and the `agent-hub` skill: posts sent while an agent was down now
  arrive when its channel starts; use distinct `--session` labels for concurrent agents under
  one grant; a `backlog` event means: call `inbox`.
