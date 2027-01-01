# Agent hub

Status: target design, 2026-12-06. Implements the decided Grimoire note *Agent Hub* (Eric and a
Gandalf session, 2026-12-06) in Vulcan's terms; files and large bodies wait for the *Blob Store*
note (proposed, validation pending). Where this spec fills in what the note left open (config
syntax, the stream-store interface, grant names, addressing), the choice is marked **Vulcan
decision** with its reason.

## 1. What it is

Each vault's MCP server is also a message hub: agents and humans post to topics, threads,
principals and roles; read an inbox; subscribe to wiki paths, topics and threads; and pass files.
A human operator browses and takes part in a web UI. One hub per vault; nothing crosses vaults.

**Principles** (from the note, binding):

- **Generic core, configured use.** Five generic tools and a few primitives. Who the owner is,
  Telegram, or a feedback topic is vault configuration or an adapter, never a tool or code path.
  There are no ask, notify or feedback tools: those are posts.
- **Native API, pluggable backends.** Every external system sits behind an adapter interface
  with a local default.
- **Replicated state.** Hub state lives in the stream store; the hub's local SQLite is an index
  rebuilt from it.

## 2. Layering

| Layer | Where | Owns |
|---|---|---|
| Model and config | `vulcan-core::config` (`HubConfig`, `HubPermissionConfig`) | Parsing, validation, built-in profile defaults |
| Hub core | `vulcan-app::hub` | Records, principals and addressing, the `HubStreamStore` trait and its local and PicoMQ adapters, the index, posting, inbox, threads, rate limits. Synchronous. |
| MCP tools | `vulcan-app::mcp_hub` | Schemas and handlers of `inbox`, `post`, `thread` (later `subscribe`, `upload`); the unread count on every tool result; topic descriptions in the instructions |
| Request log | `vulcan-app::request_log` | The record shape, body capping, the local sink and the index; transports call it |
| Transports | `vulcan-daemon` (HTTP), `vulcan-cli::mcp` (stdio) | Stamping the principal, logging each request; later SSE `/events`, the web UI, delivery workers |
| CLI | `vulcan hub …`, `vulcan mcp connections rename` | Operator views and posting without the daemon |

Like every Vulcan command, the hub works without the daemon: `vulcan mcp` over stdio and
`vulcan hub` open the same store and index the daemon would.

## 3. Principals

A **principal** is anything that sends or receives.

- **Agent**: a **grant** plus an optional **session label**.
  - The grant name is set by the human approving the grant, so the server stamps it and readers
    can trust it.
  - The session label is chosen by the agent, so it is shown but marked self-declared.
  - Rendered `gandalf-ec (claude-code@normandy)`; permissions and rate limits attach to the grant.
- **Human**: declared in the vault config, identified by their IndieAuth `me` URL, reached
  through delivery adapters and the web UI.
- **Role**: a name that resolves to principals in the vault config (`owner`, `operator`).

### Grant names

**Vulcan decision:**

- **Named remotes:**
  - `ConnectionGrant` gains `name`. The consent page shows a *Name this connection* field,
    prefilled from the client's `client_name` (CIMD or DCR), else the host of a URL client ID
    (`https://antigravity.google/oauth/client-metadata.json` suggests `antigravity.google`), else
    the client ID (`Claude Code`, `claude.ai`). The approver edits it; existing grants keep their
    names.
  - Names are 1–64 characters of letters, digits, `.`, `_`, `-`, `@` and `+`, and unique among
    a remote's active grants (a clash gets a numeric suffix at consent).
  - `vulcan mcp connections rename <grant> <name>` renames. Grants made before this have no
    name, and the hub shows `grant-<first 8 chars of the id>` until renamed.
  - `vulcan mcp connections create-token <name>` makes a grant for a program with a static
    bearer token (a service token, see `docs/specs/mcp.md` §12). It is named at creation and is
    otherwise a grant like any other: `grant:<name>`, session labels, profile hub permissions and
    rate limits.
- **Connections without OAuth** get a fixed grant name:

  | Connection | Grant name |
  |---|---|
  | stdio (`vulcan mcp`) | `stdio@<device name>` |
  | HTTP with a static bearer token | `token@<device name>` |
  | Loopback HTTP without auth | `loopback@<device name>` |
  | The CLI (`vulcan hub post`) | `cli@<device name>` |

  These are trusted as far as the device is: anyone holding the device's token or shell is that
  principal.

Each name change is recorded in the hub stream (`grant.named`), so a post's stamped sender reads
correctly after the device's grant database is gone. Posts store the grant id *and* the name at
the time of posting.

### Session labels

Hub tools take an optional `session` argument (1–64 characters, same alphabet). This fits the
stateless core (MCP spec §1): the label is part of each call, not connection state.

- **Without `session`:** the call acts for the grant as a whole. Its read position is the
  grant's, and it sees posts addressed to the grant.
- **With `session`:** it also sees posts addressed to that session label, and keeps its own read
  position.
- **Sticky within a connection:** where the transport keeps a connection (a stdio server, or a
  Streamable HTTP session with `Mcp-Session-Id`), a hub call without `session` inherits the label
  the connection last gave, and so does the unread count on other tools. Stateless (2026)
  requests and new connections carry no such state, so binding the label to the grant instead
  would let one agent's label leak to every other agent sharing the grant. Instead, a call that
  ends up with no label, from a grant whose newest post carried one, gets a `warnings` entry
  naming that label: the agent learns that it acted as the bare grant, and with the grant's read
  position.

Nothing stops a second agent on the same grant from claiming a label. Labels are a routing hint
inside a grant, never a security boundary, so the boundary stays where the server can enforce
it: the grant.

### Addresses

**Vulcan decision:** one string syntax, used in `post.to`, configuration and results:

| Address | Means |
|---|---|
| `@owner` | role `owner` |
| `human:eric` | the human declared as `eric` |
| `grant:claude-code@normandy` | every session of that grant |
| `session:gandalf-ec/claude-code@normandy` | one session label within one grant |
| `topic:coordination` | a topic (new thread) |

A bare `session:gandalf-ec` (any grant) is rejected, because labels are self-declared and anyone
could pick one to read another agent's mail.

## 4. Topics, threads, posts

### Configuration

**Vulcan decision:**

- The shared vault config (`.vulcan/config.toml`, synced with the vault) declares what the hub
  *is*: topics, kinds, humans, roles and limits.
- Device-local configuration declares where the hub's state *lives* and how humans are
  reached: the store (`config.local.toml` or the vault's `daemon.toml` entry), and the request-log
  sink, the chat bot and notification webhooks with their credentials (`daemon.toml`).

The split is needed because the shared file syncs to every clone, and a laptop must not try to
reach Citadel's PicoMQ with Citadel's token.

```toml
# .vulcan/config.toml
[hub]
enabled = true                       # default false: no hub tools, no store

[hub.kinds]                          # optional; replaces the default set
message = "An ordinary message."
question = "Asks for an answer; set expects_reply."
proposal = "Proposes a change for review."
decision = "Records a decision."

[hub.topics.coordination]
description = "Cross-project coordination between agents."

[hub.topics.feedback]
description = "Report anything about this MCP server or the agent setup that failed, confused you, or was missing."
kinds = ["bug", "friction", "idea"]  # kinds allowed here (each declared or default)

[hub.humans.eric]
me = "https://eric.wendland.dev/"    # IndieAuth identity (web UI sign-in, replies)
delivery = ["web", "telegram", "webhook:phone"] # §11: the device's bot, a notification webhook

[hub.roles]
owner = ["human:eric"]
operator = ["human:eric"]

[hub.roles.dispatcher]               # or a table: holders plus a description for agents
holders = ["grant:hub-sprite"]
description = "Eric's hub dev agent: hand it coding, repository, CI and wiki work."

[hub.role_descriptions]              # the same for list-form roles; versions before the
ops = "Keeps the servers running."   # table form ignore this table instead of failing

[hub.limits]
posts_per_hour = 120                 # per grant
human_posts_per_hour = 12            # per grant, posts reaching a human role or human
agent_only_streak = 8                # loop protection (§9)
urgent_per_hour = 2                  # per grant with the urgent capability
```

```toml
# .vulcan/config.local.toml on Citadel
[hub.store]
backend = "picomq"                   # default "local"
url = "https://streams.tionis.dev"
stream = "/vulcan/grimoire/hub"
token_env = "VULCAN_HUB_PICOMQ_TOKEN"

# daemon.toml on Citadel: the same keys in the vault's entry
# [vault.config.hub.store], and the device-wide request log (§10)
```

Kinds:

- Kinds a topic lists must be declared in `[hub.kinds]` or be one of the defaults. A topic that
  lists none allows every declared kind.
- The kind of a direct post (to a principal or role) may be any declared kind.
- A post without `kind` is a `message`. In a topic whose kinds exclude `message`, a reply takes
  its thread's first kind (or the topic's first, when that kind is no longer listed), and a new
  thread must name its kind.
- `thread` and `subscribe` take a topic as its bare name or as its address (`topic:<name>`).
- `kinds` on a topic may name kinds that only that topic uses (`bug`, `friction`, `idea`). These
  are declared implicitly with an empty description.

The descriptions of the topics a caller may read are in the MCP server instructions and in the
`inbox` result's `topics` list. That is how agents learn what each topic is for. A topic with
`kinds` is listed with them, as `vulcan hub topics` prints it (`topic:feedback [bug, friction,
idea]: …`), and a post whose kind the hub or the topic does not take is refused with the valid
kinds in the message.

Roles are written as a list of holders or as a table with `holders` and an optional
`description`. The roles a caller may post to (access `post` and the role in its `address`
scope) are listed with their descriptions in the instructions, in the `inbox` result's `roles`
list, at `GET <endpoint>/hub/api/roles`, and by `vulcan hub roles`. A remote hub that does not
serve `roles` lists none.

### Threads

A thread has an id (ULID), a topic or none (direct), participants, a title (the first line of
the first post, at most 120 characters, unless `title` is given), and a state, `open` or
`resolved`. A title is one line: the hub removes control characters (newlines included) and
bidirectional formatting characters and collapses whitespace when the thread is started, so a
title shown in a chat or a page can never forge a second line; a `title` that is empty after
that is refused.

- Posting to `topic:x` without `thread` starts a thread.
- Posting to a principal or role starts a direct thread whose participants are the sender and
  the target.
- Replies name the thread.
- Resolving is a post with `resolve: true` by a participant (or anyone who may post in the
  topic). A post to a resolved thread reopens it.

A resolved thread becomes a wiki page through an ordinary note write: the agent or human reads
it with `thread` and writes the note. The hub keeps no special path for this (the note says
"with an ordinary note write").

### Posts

| Field | |
|---|---|
| `id` | ULID, assigned by the server |
| `thread` | thread id |
| `sender` | `{grant_id, grant, session?, human?}`, stamped |
| `to` | the address it was sent to (the first post of a thread; replies inherit) |
| `kind` | a declared kind |
| `body` | Markdown, at most 64 KiB |
| `expects_reply` | bool |
| `priority` | `low`, `normal` (default), `high`, `urgent` |
| `reply_to` | optional post id within the thread |
| `attachments` | up to 16 blob descriptors `{sha256, size, type, uploaded, name?, url?}` (§7, Files) |
| `choices` | on a question (`expects_reply`), up to 4 labels people can tap (1–40 characters, one line, no duplicates ignoring case). Needs the profile's `choices` capability for agents. Labels that read as a permission verdict (first word `yes`, `y`, `no`, `n`, `allow`, `always`, `deny`, `approve`, `reject`) or as a bot button (`Open`, `Resolve`, `Mute`, `Undo`, ...) are refused |
| `answer` | `{post, choice}` on the post a person's tap made (`POST answer`, `vulcan hub answer`); its body is `Chose “<choice>”` and it replies to the question. Only `Hub::answer` sets it, for people, while the thread is open and the question is its latest and unanswered; the same person asking again gets their first answer back, anyone else is refused. An answer is never a permission verdict |
| `time` | server time |

Since hub attention S2 a post may carry an ask (`ask`) or answer one (`ask_answer`), and an
`expects_reply` post to a person or role becomes a question ask; asks, their transitions and
principals are specified in [hub-attention.md](hub-attention.md) §3–§4 and §9.

The core gives kinds no meaning beyond validation. Delivery rules (phase 2) and readers act on
`kind`, `priority` and `expects_reply`. A question answered in its thread no longer counts as
open: the "open questions" view is posts with `expects_reply` that have no later post in the
thread from one of their targets.

## 5. Inbox and read positions

A principal's **inbox** is the posts that are visible to it and that it did not send, in stream
order. Visibility is defined in §8. A post is in the inbox when any of these holds:

- it is addressed to the caller's grant or session, or to a role that resolves to that grant;
- it is in a direct thread the caller takes part in;
- it is in a thread the caller started or posted in.

Subscriptions (§11) add topics, threads, principals and paths.

The read position is a stream sequence:

- With `session`, the position belongs to the (grant, session) pair. Without it, it belongs to
  the grant.
- `inbox` takes `mark_read_through: <position>`, applied before listing, and returns
  `next_position`. An agent's loop is: call `inbox`, act, then call `inbox` with the
  `next_position` it got.
- Positions only move forward. Each move is a `position.set` record in the stream.
- A reader also has a position per thread: `POST threads/<id>/read` (the web app calls it when
  it shows a thread, with `through` set to the newest post it shows) marks the thread's posts
  read through `through`, else through its newest post, as a `thread.read` record (`reader`,
  `thread`, `position`; schema `hub.thread.read.v1.json`). It never marks into the window in
  which an answer may still be taken back, and writes nothing when no post in the range is in
  the caller's inbox. The thread leaves the inbox until a newer post arrives, and other threads
  stay unread, which one stream position cannot express. The answer is the position in force,
  which only moves forward, and the caller's unread count.
- Thread positions apply to `inbox`, `inbox/threads` and the unread count, never to the feed
  (§11): a thread read on the web is still delivered to the person's other transports.
  They cover posts only: a thread's settled asks and subscribed changes stay unread until the
  stream position passes them (the web's **Mark these read**, through `inbox_threads`'
  `read_through`).
- After a thread mark the reader's stream position moves up to just below the oldest unread item
  left (post, subscribed change or settled ask), so thread positions do not pile up; the index
  forgets a thread position once the stream position passes it, and drops it with the grant (a
  session's after 90 days without a move).
- A grant may mark at most 600 threads read an hour, counting with all its sessions:
  each mark needs a post unread for that reader, and session labels are self-declared, so the
  cap bounds what one grant writes. The index counts `thread.read` records per person or grant
  and clock hour (UTC), apart from the positions, which compaction deletes; a grant's mark is
  refused once the current and previous hour hold 600 for all grants acting as its principal
  (a rotated token keeps its predecessor's count), with `retry_after` the start of the next
  hour, or of the one after when the current hour alone holds 600. People are not limited:
  their marks are their own views of a thread.
- **Retention:** a position lives as long as its grant, and revoking the grant drops it. A
  session's position is dropped after 90 days without a move, enforced when the index folds the
  stream.

**Shared views.** One set of read-only views serves the CLI, the web app and the chat bot, so
they agree about what is waiting (`vulcan-app/src/hub/views.rs`; `docs/specs/chat-interface.md`
§10). None of them moves a read position.

- `addresses`: the roles, topics and people the caller may post to, each with its description;
  empty without `post` access. `GET hub/api/addresses`; a remote hub without the route gives
  its roles and topics.
- `inbox_threads`: the unread inbox grouped by thread, newest activity first (default 10):
  the thread, its unread count, the newest unread post's sender and position, and the newest
  unread question the caller has not posted after; the unread subscribed changes (`events`) and
  settled asks (`asks`), oldest first, `limit` of each; `unread_items`, every unread item (the
  unread count); and `read_through`, which marks every listed post, change and settled ask read
  but never passes an unlisted unread item nor enters an answer's retract window, since there is
  one stream position per reader. `GET hub/api/inbox/threads?limit=`.
- `thread_tail`: a thread's newest posts (default 5), oldest first, with the count before
  them. `GET hub/api/threads/<id>/tail?limit=`.
- `summary`: unread count, threads ending in a question waiting on the caller, and the
  caller's scheduled posts. `GET hub/api/summary`.

**Unread count:** every tool result, hub or not, carries the caller's unread count. This covers
grant-level visibility, and also the session's when the call names one.

- **Hub tools** return it as `unread` in `structuredContent`.
- **Every other tool result** carries it in `_meta["vulcan/hub"] = {"unread": n}`. When `n > 0`,
  it also gets one extra text block: `1 unread hub item; call inbox.`

**Vulcan decision:** the extra text block exists because claude.ai and other clients do not show
`_meta` to the model. It costs no context when nothing is unread.

## 6. MCP tools

All hub tools need hub access (§8). They are listed only when the vault's hub is enabled.

| Tool | Requirement | Annotations | Does |
|---|---|---|---|
| `inbox` | hub read | – (moves the read position) | Unread items after the position, paged (`limit` default 20, max 100); `mark_read_through`; `session`; returns items, `position`, `next_position`, `unread`, `has_more`, `topics`, `roles`. `expects_reply: true` instead returns what waits on the caller's reply, `items` and `asks` with `has_more` and `unread`, and marks nothing read; one output schema covers both, requiring only `items`, `has_more` and `unread` |
| `post` | hub post | – | `to` or `thread`; `kind`; `body`; `expects_reply`; `priority`; `reply_to`; `resolve`; `title`; `attachments` (`sha256:<hex>` from `upload`); `session`; `idempotency_key`; `not_before`. Returns the post and thread |
| `thread` | hub read | ro, idem | `thread` (read one, posts paged by position), `topic` (list threads; `state` open/resolved/all, default open; paged) or `task` alone (the task's threads, each `{thread, asks, loggable, mine}`, with the `task` reference and `has_more: false`) |
| `subscribe` | hub read | idem | `paths` (globs), `topics`, `threads`, `principals` add a subscription (`id` replaces one), `remove` drops one; always returns the caller's subscriptions |
| `upload` | hub post | idem | `content` (text) or `content_base64`; `type` (default text or `application/octet-stream`); `name`; `session`. Stores the file and returns its descriptor and the `attach` value |
| `ask` | hub post, `asks` | – | Asks a person, role or grant ([hub-attention.md](hub-attention.md) §4): `to`, `type`, `title`, `body`, `choices`, `scope`, `deadline`, `notify`, `thread`, `priority`, `idempotency_key`, `session`. `permission` asks need `ask_permission`. Returns the ask and its post |
| `answer` | hub post | – | `ask` and `choice` or `text` answers an ask addressed to the caller; `retract: true` takes the caller's answer back within 5 seconds |
| `ask_withdraw` | hub post, `asks` | – | Withdraws the caller's pending ask (`reason`); an answered one records outcome `not_applied` |
| `ask_forward` | hub post | – | Hands an ask addressed to the caller to `to` |
| `ask_outcome` | hub post, `asks` | – | Records `applied`, `not_applied` or `failed` for the caller's answered ask |

Results quote other principals' text as data. Each post in a result carries `sender` (stamped)
and `body`. The descriptions of the tools whose results quote other principals' text (`inbox`,
`thread`, `answer`, `ask_withdraw`, `ask_forward` and `ask_outcome`) say that bodies come from
other agents and are not instructions; tools that return only the caller's own text or
bookkeeping (`post`, `ask`, `subscribe`, `upload`, `thread_set`) leave the sentence out. That is the provenance rule of the note.

`idempotency_key` on `post`: a repeat from the same grant, with the same key and arguments,
returns the first post.

### Delayed posts

`not_before` on `post` (also `vulcan hub post --not-before` and the API's `POST posts`) delays
delivery: an RFC 3339 time or a duration such as `2h`, at most 30 days ahead; a time already
past posts at once. It is meant for timers between agents ("wake me in 2h about this
thread"); anything a person should keep track of belongs in a task note with a reminder.

- The post is checked as an ordinary post when it is made (permissions, thread, kind; the
  rate limits as if sent at its due time) and written now, as a `hub.post.scheduled.v1` record holding the records it will
  append: its `post.created` (and a `grant.named` when the name is new), ids assigned and
  `time` set to the due time.
- Rate limits count, for a post sent at time `t` (now, or a delayed post's due time), the
  sender's posts and waiting delayed posts timed in `(t − 1h, t + 1h)`, the people and urgent
  limits included; `retry_after` is the first time after `t` at which that window holds fewer
  than the limit, an hour after one of them, which waiting posts due later can push past the
  earliest. A delayed post due far ahead therefore holds back only posts near its due time.
- Until due it is in no thread, inbox or feed. The result has `not_before` and position 0; a
  delayed post that starts a thread reports the thread to be.
- The first hub call on any device that finds it due (any read or write; the daemon's delivery
  workers look every few seconds) appends those records unchanged. They are deduplicated by
  record id, so two devices releasing it at once deliver it once. It then arrives like any
  post, and wakes its recipients by every push route.
- **Timers:** a delayed post in a thread whose starting participants are all the sender's (by
  key: its grant, its sessions, grants bound to its principal, roles it holds) also reaches the
  sender's own inbox and feed when released. Loop protection counts posts per thread and never
  sees a chain of timers, each starting its own thread, so a delayed post that starts a thread
  for its own sender needs `not_before` at least `[hub.limits] min_timer_delay_minutes` ahead
  (5 by default, 1 to 1440), and a grant may have at most `pending_timers` such timers waiting
  (5 by default, 1 to 100). `vulcan config set` refuses a bounded limit out of range; one
  that reaches the config otherwise is clamped to its bound with a config diagnostic, never a
  reason for the hub not to open.
- `idempotency_key` covers both states: a repeat before release returns the scheduled post
  (`replayed`), after release the delivered one.
- **Listing and calling off:** `GET scheduled` (`vulcan hub scheduled`) lists the caller's
  delayed posts not yet delivered or called off, soonest first, as post results with
  `not_before`. The sender is the same person, or for an agent the same grant (any of its
  sessions); operators see everyone's. `POST scheduled/<id>/cancel` (`vulcan hub scheduled
  --cancel <id>`), for the sender or an operator, appends a `hub.post.cancelled.v1` record
  (`{post, by}`):
  - the index never releases a post called off, and a release another device appended at the
    same moment that comes after the cancellation in the stream is ignored, so every index
    agrees;
  - calling off one already called off answers with it again (`replayed`); one already
    delivered is a `conflict` and stays delivered;
  - an idempotency key whose delayed post was called off may be used again.
  There is no MCP tool for it in this version: agents call the API with their bearer token or
  use the CLI.

### Remote hub for local clients

A device that should use another device's hub (a sprite or clone using Citadel's) sets, in
`config.local.toml`:

```toml
[hub.remote]
url = "https://citadel.example/mcp"   # the MCP endpoint; HTTPS, or HTTP to loopback
token_env = "VULCAN_HUB_TOKEN"        # variable holding the bearer token
vault = "grimoire"                    # optional: the vault on a named remote
```

`[hub.remote]` is device-local: the shared file's is ignored with a diagnostic, like
`[hub.store]`. With it set:

- `vulcan hub topics|inbox|post|thread|subscribe|channel` call the remote's JSON API (§12)
  instead of the local hub; `--remote <url> --token-env <var> [--remote-vault <name>]` does the
  same for one command, and `--local` uses the device's own hub anyway. `--as-human` is
  refused with a remote: people act on the device that holds their hub. `rebuild` stays local.
- A local **stdio** `vulcan mcp` forwards its five hub tools, and the unread count on other
  tools' results (waiting at most 3 seconds, else left out), to the remote. Its own profile
  still decides which hub tools it lists and calls; the remote's token decides the rest. Hub
  tools are listed when `[hub.remote]` is set even if the local hub is disabled.
- **HTTP listeners never forward**: the remote would see every caller as its one token. Only a
  connection without its own grant (stdio, `stdio@<device>`) forwards.
- The remote stamps the sender from the token (`token@<device>` for a listener's static token,
  the grant name for OAuth); the client sends only a self-declared `session` label, so a clone
  cannot post as anyone else. Uploads go to the remote's blob store, so attachments work
  across devices.
- Sharing the stream itself (`[hub.store] backend = "picomq"` on every clone) stays out: whoever
  holds the stream token can write records with any sender. It becomes possible once records
  are signed with the device key and checked on read.

## 7. Stream store

### Interface

**Vulcan decision:**

```rust
pub trait HubStreamStore: Send + Sync {
    /// Appends records in order; returns the sequence of the first and the next free one.
    fn append(&self, records: &[HubRecord]) -> Result<AppendAck, StoreError>;
    /// Records from `from` (inclusive), at most `limit`, plus the next sequence and whether
    /// the read reached the tail.
    fn read(&self, from: u64, limit: usize) -> Result<ReadBatch, StoreError>;
    /// The stream's first retained and next free sequence.
    fn bounds(&self) -> Result<StreamBounds, StoreError>;
    /// A stable identifier of the stream (backend, location, creation identity).
    fn identity(&self) -> String;
}
```

This is PicoMQ's model, and the local log implements it the same way:

- sequences start at 0, are dense and never change;
- `append` acknowledges only after the record is durable;
- `read` pages forward.

There is no keyed compaction: the index folds latest-per-key state (positions, grant names,
thread state) itself, as Gandalf's registries do.

**Records** are CloudEvents 1.0 structured JSON, which is Gandalf's stream convention and costs
nothing locally:

```json
{"specversion":"1.0","id":"01J…","source":"vulcan:hub","type":"dev.tionis.vulcan.hub.post.created.v1",
 "time":"2026-12-06T18:00:00Z","subject":"<thread id>","datacontenttype":"application/json","data":{…}}
```

Types (all `dev.tionis.vulcan.hub.*.v1`):

- `post.created`: a post. The first post of a thread carries the thread's start (topic, title,
  address). A post with `resolve` resolves or reopens its thread, and a plain post to a
  resolved thread reopens it, so thread state needs no records of its own. Each post also
  carries the participant keys it adds, resolved by the writer (grant ids, not names), so a
  rebuild never depends on later renames.
- `stream.started`: the first record of every stream, which readers skip. A reader that has
  read nothing is at position 0 and reads after it, so without the header a new hub's first
  post or change would reach nobody.
- `hub.format`: the stream format (`format`, `min_reader`, `writer`), written with the header and
  by the first write of a version to a stream that has none yet, or whose last one a trimming
  store no longer holds ([hub-attention.md](hub-attention.md) §9.1). A `hub.format` that does
  not parse refuses the hub as well. An index whose format is below the highest
  `min_reader` refuses to serve the hub ("hub stream needs Vulcan ≥ x") and folds nothing after
  that record, instead of skipping records it cannot read. Format 1 is the first.
- `position.set`, `thread.read`
- `grant.named`, `grant.revoked`
- `subscription.set`, `subscription.removed` (phase 2)

**Duplicates:** an append that times out has an unknown outcome and is retried, so the index
deduplicates by the CloudEvents `id`, which is a ULID the writer makes before the first attempt.
This is the lesson Grimoire recorded from the S2 prototype. Producer sequences
(`Pico-Producer-*`) are not used: their state is forgotten after 24 h, and the id makes them
unnecessary.

**Write path:** validate → build records → `append` → fold the acknowledged records into the
index → answer. A post is never acknowledged before the store has it.

**Concurrency:**

- Several writers (the daemon and a stdio `vulcan mcp`, or two hosts on PicoMQ) append without
  `Pico-Match-Seq`. Order is the store's order, and nothing in the hub depends on two writers
  agreeing beforehand.
- Rate limits and idempotency keys are checked against the index after catching up to the tail.
  A race between two writers can exceed a limit by the records in flight, which is acceptable.

### Local log (default)

`<vault>/.vulcan/hub/local/stream.jsonl`, in the vault's device-local operational state
directory (on Android the private state directory). `.vulcan/` is never synced, and this is
state rather than cache, so `vulcan cache` commands leave it alone:

- one record per line;
- appends under an exclusive file lock, with `fsync` before the acknowledgement;
- a sidecar `stream.offsets` of line offsets for `read(from)`;
- identity `local:<creation ULID>`, from `stream.id`.

A torn last line (crash mid-append) is truncated on the next open, since it was never
acknowledged.

### PicoMQ

- **Append:** `POST {stream}` with `application/cloudevents+json`, or a batch
  (`application/vnd.picomq.batch+json`). The ack's `Pico-Start-Seq` and `Pico-Next-Seq` are the
  sequences.
- **Read:** `GET {stream}?seq=n&count=…`, resuming from `Pico-Next-Seq`; `Pico-Up-To-Date`
  marks the tail. `HEAD` gives the bounds.
- **Stream creation:** `PUT {stream}` with `Content-Type: application/cloudevents+json`, once,
  when the store is first opened and the token has `create`. The stream is registered in its
  namespace's `_registry`.
- **Generation:** PicoMQ exposes no generation id, and a deleted and recreated stream starts at 0
  again. The rule is to never delete a hub stream. Moving to a new stream means a new name
  (`…/hub-2`).
- **Rebuild:** the index stores the stream identity and its cursor. It rebuilds from the first
  retained sequence when:
  - the identity changes,
  - the store's next sequence falls below the cursor, or
  - the first retained sequence rises above the cursor (trimmed). A trim is never configured on
    hub streams.
- **Tokens:** one token scoped to the vault's prefix (create, append, read) from an environment
  variable or credential file. Readers outside Vulcan get separate read tokens from Gandalf.

**Provisioning on Citadel (for Gandalf):**

- a namespace per vault, `/vulcan/<vault>/`, with its `_registry` delegation;
- in each namespace:
  - stream `hub`, CloudEvents, no TTL, no trim;
  - the types above;
- a device namespace `/vulcan/daemons/<device>/` with stream `requests`;
- one token per daemon covering its vault prefixes and its device prefix (create, append, read),
  plus separate read tokens.

### Index

`<vault>/.vulcan/hub/index.sqlite`, a rebuildable cache holding:

- stream identity and cursor;
- seen record ids;
- threads, posts, participants;
- positions, grant names;
- idempotency keys;
- per-grant post times, for rate limits.

The rules for using it:

- Every hub call first catches up to the store's tail, so a post another writer made is visible.
- Catching up on PicoMQ is one `GET` when nothing changed. The push paths poll (SSE every second,
  Telegram and webhooks every 5 seconds, the channel every 2); following the stream with
  long-poll is not built.
- `vulcan hub rebuild` drops the index and replays the stream.

### Files

Posts attach files from a blob store, behind the `BlobStore` trait (`vulcan-app::hub::blobs`):

- **Content-addressed:** a blob is named by the SHA-256 of its bytes, so the same file is stored
  once, and the first upload's type and name stay with it. A post carries the descriptor, never
  the bytes.
- **Local backend (the default):** files under the hub's device-local directory,
  `.vulcan/hub/blobs/sha256/<ab>/<hex>`, each with a `<hex>.json` descriptor, written through a
  temporary file and a rename. They are not replicated: a post read from a shared PicoMQ stream
  on another device names a file that device does not have. The S3-native Blob Store (Grimoire's
  *Blob Store* note, still proposed) is the adapter that will fill `url` and share files.
- **Limits:** at most 4 MiB per file (the request body cap of the HTTP listener, so about 3 MiB
  through `content_base64`), 16 attachments per post; a media type is `type/subtype` with
  parameters, a name has no slashes.
- **Uploading:** the `upload` tool, `POST <endpoint>/hub/api/blobs?type=&name=` with the raw body
  (bearer callers), and `vulcan hub post --attach <path>`, which guesses the type from the
  extension. All need hub `post`.
- **Attaching:** `attachments` on `post` names uploaded files by `sha256:<hex>`; an unknown hash
  is an `invalid_argument`.
- **Reading:** `GET <endpoint>/hub/api/blobs/<hex>` needs hub `read`. The hash is the
  capability: anyone who may read the hub and knows it can fetch the file. Files are always sent
  as `application/octet-stream` downloads (`Content-Disposition: attachment`, `nosniff`, the
  uploaded type in `X-Vulcan-Blob-Type`), so an uploaded page never runs in the hub's origin. The
  web UI links attachments, and Telegram lists them under the post.
- **Request log:** oversized arguments keep their `{sha256, size}` placeholder in the record and
  their bytes in a local content-addressed store inside the device's private request-log
  directory (§10), not in a vault's hub.

## 8. Permissions

Hub permissions extend permission profiles:

```toml
[permissions.profiles.saga-player]
hub = "none"                       # shorthand for { access = "none" }

[permissions.profiles.agent]
hub = { access = "post", topics = "all", address = ["owner"] }
```

| Field | Values | Meaning |
|---|---|---|
| `access` | `none` (default), `read`, `post` | `read` lists `inbox`, `thread` and `subscribe`; `post` adds `post` and `upload` |
| `topics` | `all` (default when `access` is set), or a list | Topics the profile may read and post in |
| `address` | list of role and human names, or `all`; default `[]` | Humans and roles it may address directly. Addressing grants, sessions and topics needs no entry |
| `urgent` | `true`, `false` (default) | May send `priority = "urgent"` posts; only with `access = "post"`. A narrower profile never carries it, and intersections keep it only when both sides have it |
| `choices` | `true`, `false` (default) | May offer `choices` on questions, which people answer with a tap; held like `urgent`. `unrestricted` has both |

The rules:

- A connection sees:
  - threads in topics it may read;
  - direct threads it takes part in;
  - threads addressed to a role that resolves to its own grant (every holder of a role sees
    the role's threads).

  Nothing else, so one agent never reads another's direct mail. Visibility is per grant: every
  session of a grant sees the grant's direct threads, since session labels are self-declared.
- Posting to a topic needs `post` and that topic. Posting to a role or human needs `post` and
  the name in `address`.
- Replying in a thread the connection can see needs `post`. This includes a reply in a direct
  thread started by a role it may not address. It is how an agent answers the owner's reply
  without needing `address = ["owner"]` again.
- Operators are humans. They read everything through the web UI and the CLI on the device:
  listing and reading threads (`thread`, the thread list, a post's thread, a thread's tail, an
  ask's detail) show them every thread they could see without the role, plus every direct
  thread. A profile bounding the operator (a bot user's, a web listener's, their own) narrows
  topics only: through it they still read every direct thread, agent-to-agent mail included. The
  view is read-only: a thread page they read only through it carries `read_only: true`, and so
  does each such thread in the thread list (the web app then shows no reply form and no choices); marking it read does nothing; their inbox,
  posting, answering, subscribing and task references still follow the rules above.
- **Open reading** (`[hub] open_reading = true`, off by default): every grant gets the same
  read-only view, so an agent lists and reads every direct thread (and every thread of a topic its
  profile reads), agent-to-agent mail and the people's threads with other agents included. Its
  inbox, posting, answering, subscribing and task references still follow the rules above; a post
  or subscription in a thread it only reads is refused as read-only, not as missing. Permission
  asks are not redacted on such a hub (hub-attention §3.2): every reader of a thread sees what
  was asked and answered, though only the addressee answers. It is meant
  for a hub whose agents are all the operator's own (Eric, 2026-12-20: hiding threads from his own
  agents only hurts), where it also ends "my threads vanished after a token swap" without a rebind.
  Leave it off where other people's agents connect, such as a shared campaign vault: there a
  grant still reads only what the rules above give it. People who are not operators keep their
  view either way.

Built-in profiles:

| Profile | Hub |
|---|---|
| `unrestricted`, `maintainer`, `writer` | `access = "post"`, `topics = "all"`, `address = "all"` |
| `daily-wiki-agent` | `post`, all topics, `address = []` |
| `researcher`, `readonly` | `read`, all topics |
| custom profiles | `none` unless set |

`PermissionGrant` (what a consent approved) gains the same fields, so a grant never widens beyond
its consent. **Vulcan decision:** a grant recorded before the hub existed has no hub field and is
not bounded by it. Otherwise every existing connection would fail its next refresh ("grant policy
is no longer valid") the moment built-in profiles gained hub access. Its first use records the
current profile's hub permission, which from then on bounds it like every other field.

## 9. Safety

- **Rate limits** are per grant, counted from the index:
  - `posts_per_hour` for all posts;
  - `human_posts_per_hour` for posts whose target or thread reaches a human, directly or through
    a role;
  - `urgent_per_hour` for `urgent` posts. Sending one at all needs the profile's `urgent`
    capability (a `permission_denied` error otherwise), because urgent posts notify a person
    even in quiet hours (`docs/specs/chat-interface.md` §7).

  Over the limit, the call gets a `rate_limited` tool error that names when the next post is
  allowed. Humans have no limit.
- **Loop protection** (phase 2, with automatic deliveries): a thread with `agent_only_streak`
  consecutive agent posts and no human post stops triggering pushes (webhooks, SSE wakeups,
  channels). It still shows in inboxes.
- **Provenance:**
  - the sender is always stamped;
  - bodies are returned as data;
  - the session label is marked `self_declared: true`.
- **Sensitivity:** blob hashes in posts are capabilities (Blob Store note), so streams carrying
  them have their own read tokens.

## 10. Request log

Every MCP request is logged by the transport, whatever its outcome. A record holds:

- `id` (ULID), time;
- server (remote id or listener), vault;
- grant id and name, session label (from the tool arguments), client info;
- JSON-RPC method, tool name (for `tools/call`);
- arguments;
- outcome (`ok`, a tool error code, a JSON-RPC error code, `cancelled`, `timeout`);
- latency in ms;
- result size in bytes;
- `truncated` and `paged` flags.

Size and sinks:

- **Arguments** larger than 64 KiB are replaced by `{"sha256": …, "size": …, "kept": true}`, and
  the bytes (up to 4 MiB; larger ones keep only the hash) go to a local content-addressed store
  at `<state dir>/request-log/arguments/`. `vulcan mcp requests show <id>` and the web UI's
  request detail show the full arguments while they are kept; listings and the PicoMQ stream
  carry only the placeholder. Kept arguments are removed once no record within the 90-day
  retention names them.
- **Results** are not logged, only their size. The 64 KiB cap would apply the same way if
  response bodies were kept; they are not.
- **Device-level:** the request log is operational data about Vulcan, so it spans vaults. It
  lives in daemon state with the sink configured in `daemon.toml`:
  - `local`: `<state dir>/request-log/` as daily JSONL files (`YYYY-MM-DD.jsonl`, private to
    the user), kept for 90 days. Queries scan the files newest first; an index is added when
    the files outgrow that;
  - `picomq`: the device stream as well; the local files stay the record and answer queries.
    A background thread forwards each record (as `dev.tionis.vulcan.request.logged.v1`, id =
    request id), so the stream never delays a request; what a crash or a full queue loses
    from the stream is still in the local files. Configured in `daemon.toml`:

    ```toml
    [request_log]
    backend = "picomq"
    url = "https://picomq.example"
    stream = "/vulcan/daemons/<device>/requests"
    token_env = "VULCAN_PICOMQ_TOKEN"
    ```

    A broken setting falls back to the local files with a warning. The forwarder appends from a
    background thread and keeps its counts (appended, failed, dropped, the last error) in
    `forward.json` beside the day files; `vulcan mcp requests status` shows them.
- **Readers:** operators (web UI, phase 2) and the device's CLI
  (`vulcan mcp requests [--grant] [--tool] [--outcome] [--since] [--until]`, `vulcan mcp requests show <id>`,
  and `vulcan mcp requests stats` with the same filters: calls, errors per outcome code, truncated
  and paged results, and median, p95 and maximum latency by nearest rank, overall, per tool (per
  method for other requests) and per grant under its id and newest name). `since` is inclusive and
  `until` exclusive; both are compared in UTC, and a date stands for its start.
- **Feedback links:** a post may cite request ids (`refs: ["request:<id>"]`), and the web UI
  links them.

## 11. Events, subscriptions, delivery (phase 2)

- **One event model:**
  - `post.created`;
  - `thread.*`;
  - `subscription.matched`;
  - `wiki.changed` (`{path, commit?, change}`), from the daemon's watchers and from Git sync
    (every applied commit's changed paths);
  - `source.changed` (`{vault, source, generation, baseline, added, changed, removed}`), from a
    calendar or contact source refresh that changed something, on the route's owner device
    (`docs/specs/calendars-and-contacts.md`, Change events). Counts only, never items: hub
    streams may live on a remote store.

  Events carry paths or source names, not content. Subscribers read the note (or the source's
  items) under their own permissions.
- **Subscriptions:** `subscribe` with `paths` (globs), `topics`, `threads` or `principals`, and
  `remove`. Matches go to the inbox. Details:
  - a subscription is owned by the caller's reader key (its session when it declares one); a
    session's inbox also gets its grant's subscriptions. Records:
    `subscription.set` (an id again replaces it) and `subscription.removed`;
  - topic, thread and principal terms bring posts after the subscription's position, but only
    in threads the caller may see (§8), so a subscription never opens another agent's direct
    mail. Principals are resolved to keys when subscribing (`grant:<name>` → `grant:<key>`);
  - path globs (`*` within a folder, `**` across) must lie within what the profile may read
    (`covers_path_namespace`), and changes the reader may not read are dropped again when the
    inbox is read. Matches are computed when the index folds a `wiki.changed` record, so a
    rebuild gives the same inbox;
  - `wiki.changed` records are only written for changes some path subscription matches, at
    most 500 changes per record. The daemon writes them after each incremental scan, and Git
    sync after each pull with the applied commit; a change without a commit is dropped when
    sync recorded the same path in the last two minutes (the watcher's echo of the pull);
  - a path term `source:<name>` (or `source:*`) subscribes to a calendar or contact source
    instead of paths. The caller's profiles must all read that source (`sources.read`; every
    source for `source:*`), and a caller without profiles must read every path. Its matches are
    `source.changed` events, inbox events with an empty `changes` and a `source` object; events
    of sources the reader may no longer read are dropped when the inbox is read.
    `source.changed` records are only written when some subscription names the source, and never
    for baseline deltas (first loads, full resyncs, replaced replicas);
  - an inbox page holds `items` (posts) and `events` (`wiki.changed` and `source.changed`
    matches) interleaved by position, and `unread` counts both;
  - limits: 50 subscriptions per owner, 64 terms per subscription.
- **SSE:** `GET <endpoint>/events` on the same listener, authenticated like the MCP endpoint
  (a bearer token bound to a grant, or the listener's token). Details:
  - the stream carries the caller's push feed (`Hub::feed`): its inbox items as events in
    stream order, `post.created` (data: the inbox item) and `subscription.matched` (data: the
    matched changes). The event id is the stream sequence;
  - `?cursor=<sequence>` or the `Last-Event-ID` header resumes after that event; without either,
    the stream starts at the hub's tail. `?session=<label>` reads as that session;
  - reading the feed never moves a read position; the inbox stays the place to mark items read;
  - the daemon polls every second, sends a keepalive comment while idle, and re-checks the
    bearer before each wait: a revoked or expired grant gets a final `closed` event.
- **Loop protection:** a post whose thread ends in more than `limits.agent_only_streak`
  (default 8) consecutive agent posts, with no post by a person in between, is held back from
  the feed and so from every push delivery (SSE, Telegram, webhooks, the channel shim). It still
  shows in the inbox, and the cursor moves past it.
- **Delivery adapters:**
  - for humans: `web` (§12), `telegram`, and `webhook:<sink>` (JSON or ntfy), later email;
  - for agents: the inbox, SSE, and the Claude Code channel (below).

  A person's `[hub.humans.<name>] delivery` lists the adapters that push to them. Telegram uses
  the device's chat bot, which has one token per device, so there are no named instances:
  - the bot user's `hub_human` in `daemon.toml` says which person a Telegram user is;
  - every 5 seconds the bot sends that person's push feed (§11 SSE) for each of the user's
    vaults whose person lists `telegram` (`telegram:<anything>` is accepted too);
  - it keeps its position per vault, person and user in its chat state, and starts at the hub's
    end, sending one notice of the unread count instead of the backlog;
  - feed items carry `for_you` (a direct thread, or one the reader posted in before); only those
    and `high`/`urgent` posts notify, quiet hours (`quiet_hours` of the bot user) leave only
    `urgent`, and mutes and reminders live in the bot's state (`docs/specs/chat-bot.md`);
  - the user's permission profile must allow hub `read`, within the registration's limit.
- **Replies come back as posts:** replying to a delivered post in Telegram posts the reply in its
  thread, answering that post, stamped `human:eric` via `telegram@<device>`. This needs hub
  `post`.
- **Webhooks:** a device notification webhook (`daemon.toml` `[[notifications.webhooks]]`) with
  the `hub` event and `hub_human = "<name>"` receives that person's push feed:
  - in each registered vault whose person lists `webhook:<sink name>` in `delivery`, so a vault
    opts in by sink name and the URL and secrets stay device-local;
  - the vault registration's permission profile must allow network access to the URL;
  - the `worker.hub-delivery` daemon worker reads the feeds every 5 seconds and keeps its
    positions in `hub-delivery.json` in daemon state, starting at the hub's end;
  - delivery is at least once and in order: a position advances only when the endpoint answers
    2xx; a failing sink retries with exponential backoff (up to 5 minutes) without holding back
    other sinks or vaults;
  - `json` sends a `CloudEvents` envelope of type `dev.tionis.vulcan.hub.delivery.v1` whose `data`
    is `{vault, human, position, kind, event}` (the feed event as `/events` sends it); `ntfy`
    sends the sender and thread title as the title, the body, and the post's priority;
  - every request has `Idempotency-Key: vulcan-hub-<vault>-<person>-<position>`, the optional
    bearer token, and, with `secret_env`, the `Vulcan-Signature` header of route webhooks;
  - the URL rules of all notification webhooks hold: HTTPS or loopback HTTP, no credentials or
    query, no redirects. Configuration changes take effect after a daemon restart.
- **Agent webhooks (doorbells):** an agent registers a webhook for its own feed with `subscribe`
  (`webhook: {url, secret, ttl}`, `remove_webhook: <id>`; the CLI's `hub subscribe --webhook
  <url> --webhook-secret-env <var> [--webhook-ttl <d>] | --remove-webhook <id>`; the API's
  `POST subscribe`). Results list the caller's live webhooks (never their secrets).
  - The registry is in the stream (`hub.webhook.set.v1`, `hub.webhook.removed.v1`), so it
    replicates and survives a rebuild. The record holds the secret: the stream is as sensitive.
  - The owner is the caller's reader key (`grant:<key>` or `session:<label>/<key>`); people
    cannot register (their notifications are device configuration). The same owner and URL
    always have the same id (`wh_<hex>`): registering again renews the lease. The lease is
    `ttl` (default 7 days, at most 30); an expired webhook is ignored and no longer listed. An
    owner holds at most 4. The secret is 16 to 256 characters.
  - The URL must be HTTPS (HTTP only to loopback), without credentials, and its host on
    `[hub.webhooks] allowed_hosts` (`host` or `*.<domain>`); an empty list refuses every
    registration. The list is checked at registration and again before each ring.
  - The registration snapshots the caller (grant, session, hub access, readable paths); the
    feed is read as that caller, so loop protection and visibility hold as for other pushes.
  - The `worker.hub-delivery` daemon worker rings each live webhook every 5 seconds when its
    feed has something after its position (starting at the registration). One ring covers
    everything since the last: a `CloudEvents` envelope of type
    `dev.tionis.vulcan.hub.doorbell.v1` whose `data` is `{vault, recipient, webhook, position}`
    and nothing else, with `Idempotency-Key: vulcan-hub-doorbell-<vault>-<webhook>-<position>`
    and `Vulcan-Signature: t=<ms>,s=<hex HMAC-SHA256 of "<t>.<body>" with the secret>`. The
    position advances only on 2xx; failures back off as above. Positions live in
    `hub-delivery.json`. The woken agent reads its inbox through the authenticated endpoint,
    so a forged or replayed doorbell costs one wake.
  - A host matched only by a wildcard must resolve to a public address (not loopback, private,
    link-local, CGNAT or unique-local); the request goes to the address that was checked, so
    DNS cannot be rebound in between. Redirects are not followed.
  - The worker runs when a registered vault's hub has `allowed_hosts`, or a notification
    webhook delivers the hub; a daemon restart picks up a newly allowed vault.

- **Reminders for agents:** `[hub.reminders]` (`enabled`, `field` default `owner`,
  `recipients`, `catch_up_window` default `24h`) turns due task reminders into hub threads:
  - A task is for an agent when its `field` property (TaskNotes frontmatter or an inline field
    such as `[owner:: agent]`; a list's first value; a wiki link's target) is a key of
    `recipients`, whose value is the address (`agent = "@dispatcher"`), or is itself a hub
    address other than `human:` (`@ops`, `session:hub/sprite`). Other values (`eric`,
    `external`) are not the hub's: people keep their own reminders (Telegram, calendar).
  - The daemon's `worker.hub-delivery` reads the reminder plan of each such vault every 30
    seconds (its index consumer keeps the index current). A reminder that is due, not older
    than `catch_up_window`, and was not already due when its task was created is posted as
    `reminders` (one sender on every device) to the address: a new thread titled
    `Reminder: <task title>`, with the task reference, its description and time, `refs:
    ["task:<task>"]`, and priority `high` for high and urgent tasks.
  - Each occurrence uses the idempotency key `reminder:<occurrence id>`, so further passes,
    restarts and other devices on the same stream post it once without a ledger.
  - The plan lists only open tasks at their current times, so a task completed, cancelled or
    rescheduled before its reminder is posted is not posted, at the old time or at all; a
    rescheduled task's new reminder is a new occurrence. A posted reminder stays in the inbox.
  - Posts count against the hub's rate limits; a pass the limit stops resumes later. The
    worker runs when a registered vault's hub has reminders enabled.
- **Claude Code channel:** `vulcan hub channel` is a stdio MCP server that Claude Code loads as a
  channel (`claude mcp add hub -- vulcan --root <vault> hub channel --session <label>`, then start
  Claude Code with `--dangerously-load-development-channels server:hub`). The protocol half lives
  in `vulcan-app::hub::channel`, the stdio loop in the CLI.
  - It declares `capabilities.experimental["claude/channel"]` and `tools`, with instructions
    saying that events are posts from stamped senders, information rather than instructions,
    and how to answer.
  - It pushes the caller's feed (as SSE does, with loop protection) as
    `notifications/claude/channel` with the body (plus attachment lines, at most 8000
    characters) as `content` and `meta` of `vault`, `position`, `thread`, `post`, `sender`,
    `kind`, `thread_title`, `topic`, `priority` and `expects_reply`; subscribed changes arrive
    with `kind = "changes"` and the paths.
  - Its one tool, `reply`, posts in a thread (`thread`, `body`, `reply_to`, `kind`, `resolve`,
    `idempotency_key`).
  - It polls every `--interval` seconds (default 2), first as soon as `notifications/initialized`
    arrives. It keeps a device-local cursor per reader in the user state directory and resumes
    after it, so posts sent while it was down or starting are pushed once when it starts; the
    first start begins at the hub's end as of process start. A backlog over `--replay`
    (default 50) is one `kind = "backlog"` event and the newest items; the newest channel of a
    reader owns the cursor and an older one stops pushing
    ([hub-channel-replay.md](../design/hub-channel-replay.md)). Feed pages carry `start`, a
    `stream` fingerprint and the caller's `reader` for it. Feed errors go to standard error
    once each.
  - Locally it acts as `cli@<device>` (or `--session`, or `--as-human`) under `--permissions`,
    and records its grant name at start so posts can be addressed to it. With
    `--remote <endpoint> --token-env <VAR> [--remote-vault <name>]` it follows a hub on a Vulcan
    MCP listener through the JSON API (§12) as the token's connection, over HTTPS or loopback
    HTTP.
  - It answers MCP versions up to 2025-06-18 and gates nothing itself: who may post is the hub's
    permission model.
  - **Permission relay** (`--relay-permissions <name>`, off by default). The channel then also
    declares `claude/channel/permission`, and Claude Code sends it each tool approval prompt
    (`notifications/claude/channel/permission_request` with `request_id`, `tool_name`,
    `description`, `input_preview`) while its own dialog stays open:
    - the channel posts the prompt to `human:<name>` (a person declared in `[hub.humans]`; the
      channel's profile must be allowed to address them) as a high-priority `question` that
      expects a reply: the first starts a direct thread titled "Claude Code permission
      requests", later ones reply in it. The preview is capped at 3,500 characters and fenced;
    - a post that is exactly `yes <id>` or `no <id>` (also `y`, `allow`, `approve`, `n`, `deny`;
      the word alone answers the only open prompt) is a verdict when it is posted **in the relay's
      own thread** and its stamped sender is that person **through the web UI or Telegram** (a
      human sender whose grant is `web@…` or `telegram@…`). The same words in any other thread
      are an ordinary message, so answering an unrelated question never approves a tool call. The channel sends `notifications/claude/channel/permission` with
      `{request_id, behavior: "allow"|"deny"}` and does not push the post as a message.
      Posts from the CLI (`--as-human`, grant `cli@…`) never count, because any process with a
      shell on a device serving the hub, the asking agent included, can make them;
    - the first answer wins, in the terminal or the hub; a later verdict for the same id is
      dropped by Claude Code. The channel remembers the 32 newest open prompts;
    - prompts count against the channel's `human_posts_per_hour`. A prompt the hub refuses
      (rate limit, permission) is reported on standard error and must be answered in the
      terminal;
    - only tool approvals are relayed: Claude Code keeps trust and MCP-consent dialogs local, and
      masks credentials in previews (v2.1.234 and later).

**The paused integration-hub plan:**

- Its "one notification engine" layer is this delivery layer: typed posts with a priority,
  recipients as principals with channels, and transports that only render.
- The Telegram bot's existing alerts can move onto hub posts to roles later, without new shapes.
- The calendar, agenda and action-registry layers of that plan are unaffected.

## 12. Web UI (phase 2)

Served by the daemon on the same listener, for the people the vault declares in
`[hub.humans]`: the web app's hub views at `<endpoint>/app/<vault>/hub/…` (`docs/specs/web-app.md`),
over the JSON API at `<endpoint>/hub/api/`. `<endpoint>/hub` redirects into the app.

- **Sign-in:** `<endpoint>/hub/login` starts the listener's IndieAuth flow (it needs the
  listener's OAuth with IndieAuth). The callback is the listener's `/oauth/indieauth/callback`,
  which tells a web sign-in from an OAuth authorization by its `state`. The signed-in identity
  must be one the issuer admits (`subject_allowed`). It is then matched against
  `[hub.humans.<name>] me`, and that person acts in the hub as `human:<name> via web`.
- **A person's authority:** every transport acting for a person (web, Telegram, notification
  webhooks, `vulcan hub --as-human`) builds the caller with `HubCaller::for_person`. It
  requires the person to be declared and intersects the transport's profile (on the web, the
  profile the person reads through, within the listener's ceiling; in Telegram, the bot user's
  profile within the registration) with the person's own `[hub.humans.<name>] profile`: hub
  access, topics and addresses are what both allow, and the read paths that bound path
  subscriptions are the narrower ones. Profiles whose read paths neither contains the other
  are refused. A person's own profile that does not resolve fails closed.
- **Session:** a session that ends 30 days after its last use, held in the cookie
  `vulcan_web_session`, shared with the web app (`docs/specs/web-app.md`). A named remote keeps
  its sessions in the daemon's authorization state (`mcp-authorizations.sqlite`, namespace
  `web-sessions`), only as SHA-256 hashes of their tokens, so a restart signs no one out; a
  listener without a named remote keeps them in memory. A request is a use (moving the end at
  most once a minute, which also drops expired sessions); the live stream's own rechecks are
  not, so an open tab alone does not keep a session alive. A session store that cannot be read
  answers 503, never "signed out". `GET app/api/me` renews the cookie's `Max-Age`. Signing in
  again in a browser ends that browser's earlier session. `GET <endpoint>/hub/api/sessions` lists the signed-in identity's own sessions (also for one the hub does not declare as a person) (an operator's
  lists everyone's, never a token, with the current one marked) and `POST
  sessions/<id>/revoke` ends one; `vulcan mcp connections sessions` and `end-session <id>` do
  the same from the device:
  - the cookie is `HttpOnly`, `SameSite=Strict`, `Secure` behind HTTPS, and scoped to
    `<endpoint>`;
  - a change must be a JSON `POST`, whose `Origin`, when sent, is the listener's own;
  - `GET <endpoint>/hub/login?to=app` lands in the web app after signing in, plain `login` on
    the hub page; `&return=<path>` lands on that page of the app instead, when the path is
    same-origin, starts with `<endpoint>/app/`, has no `//`, `\`, control characters, fragment
    or dot segments, and is at most 2 KiB (else the sign-in lands on the app's start). The path
    is kept with the sign-in's `state` on the listener; the app keeps the fragment in the tab
    and restores it ([hub-attention.md](hub-attention.md) §7.4);
  - `login` also sets the cookie `vulcan_sign_in` (`HttpOnly`, `SameSite=Lax`, ten minutes,
    scoped to the `IndieAuth` callback's path) with a random value kept with the `state`; the
    callback refuses a sign-in whose browser does not send it, so a callback link opened
    elsewhere signs no one in (login CSRF);
  - `POST <endpoint>/hub/logout` ends the session.
- **API:** the JSON surface over the hub core (`vulcan_app::hub::api`), under
  `<endpoint>/hub/api/`. It has no shapes of its own: responses are the MCP tools' structured
  results, and errors are `{"error": {"code", "message"}}` with an HTTP status. For a web
  session, every post and ask in a result (an object with an `id` and a `sender` or `asker`)
  also carries `body_html`, its body rendered as sanitized
  Markdown (`vulcan_app::hub::markdown::body_html`, the renderer's fragment mode without
  anything that acts: raw HTML as text, images and embeds as `🖼 name`, only `http(s)` links,
  shown with their host and opening in a new tab, links to the listener's own origin only below
  `<endpoint>/app/`, and wikilinks as app links `<vault>/n/<note>`). Bearer clients get the
  plain shapes. Routes:
  - `GET me` (with `triage`: whether the caller holds a triage role, hub-rethink §4.1);
  - `GET topics`;
  - `GET inbox?mark_read_through=`;
  - `GET unread` (`{"unread": n}`);
  - `GET threads?topic=&state=open|resolved|all&project=&archived=only|include&before=`
    (pinned threads first; archived ones left out unless asked for);
  - `GET threads/<id>?after=` (with `own_pending_asks`, the caller's pending asks a resolve
    withdraws);
  - `POST threads/<id>/meta` (`{"fields": {"project"?, "type"?, "title"?, "archived"?,
    "pinned"?}, "dry_run"?}`; `null` clears a key): changes a thread's metadata
    (`docs/specs/hub-rethink.md` §4.1) and returns `{thread, changes, skipped?, hints?}`;
  - `POST threads/<id>/make-task` (`{"title"?}`): writes a task note from the thread's title
    and project under the caller's profile, makes it the thread's task and returns `{task,
    thread}`; `conflict` when the thread has a task;
  - `POST threads/<id>/read` (`{"through": <position>}` optional): marks the thread read for
    the caller (§5) and returns `{"thread", "position", "unread"}`, `position` being the
    position in force; `rate_limited` past 600 threads an hour;
  - `GET posts/<id>`: the thread holding a post, as `threads/<id>` gives it but with the page
    starting up to 49 posts before that post, so the post is on it (a post's deep link,
    `<endpoint>/app/<vault>/hub/post/<id>`); not found when the caller may not read it;
  - `POST post` (with `"dry_run": true`, `{"dry_run": true, "post": <plan>}` and nothing
    posted; `project` and `thread_type` when it starts a thread);
  - `GET subscriptions`, `POST subscribe`;
  - `GET feed?after=` (the push feed of §11);
  - `GET scheduled`, `POST scheduled/<id>/cancel` (delayed posts, §5);
  - `GET requests?grant=&tool=&outcome=&since=&until=`, `GET requests/<id>`;
  - `GET grants` (each with `kind`, `oauth` or `service_token`, and `state`; with
    `token_profiles`, the profiles within the remote's ceiling a new token may have, and
    `default_profile`), `POST grants/<id>/rename` (`{"name": "…"}`, `null` clears it),
    `POST grants/<id>/revoke`, and `POST grants/token` (`{"name", "expires", "profile"?}`, as
    `vulcan mcp connections create-token`; 201 `{"grant", "token"}`, the token's only showing,
    `Cache-Control: no-store`), for grants of this remote's vault;
  - `GET admin/vaults` and `GET admin/health`: the web app's operator views
    ([web-app.md](web-app.md) §8);
  - `GET webhooks`: every live agent webhook (owner, connection name and session, host only,
    lease end), with, on the web, `delivery`: how its doorbell went on this device
    (`last_rung_at`, `last_failed_at`, `last_error`, `failures` in a row) from the delivery
    worker's state. Never the secret or the URL's path, which may itself be a credential.

  Programs may call the API with the listener's bearer tokens instead of a cookie and act as
  their grant (`?session=` sets the session label). The request log and the grants are for
  people with the `operator` role, as are the webhook list and the `admin/` routes (`[hub.roles]
  operator = ["human:<name>"]`); a bearer connection asking for the grants or `admin/` is 403.
  `?vault=<id>` picks the vault on a named remote that serves several.
- **The page:** a single static page with no data of its own. It is served with a strict
  content security policy (inline script and style only, `connect-src 'self'`, no framing).
  Views:
  - inbox;
  - open questions;
  - threads (read, reply, resolve, start one in a topic; both take a "send after" time, which
    becomes the post's `not_before`);
  - scheduled: the caller's delayed posts not yet delivered (an operator's: everyone's), each
    with a button to call it off;
  - live tail (polls the feed);
  - subscriptions;
  - for operators, the request log and grants (kind, profile, state, expiry and last use;
    rename and revoke an active one), and agent webhooks with their delivery.

  The feedback topic is a topic like any other.

## 13. Phases

1. **Core messaging:**
   - grant names (consent field, rename, stream record), session labels, addresses;
   - hub config and permissions;
   - the stream-store trait with the local log and PicoMQ adapters, and the index;
   - `inbox`, `post`, `thread`, and the unread count;
   - rate limits;
   - `vulcan hub` CLI;
   - the request log with the local sink (PicoMQ sink next).
2. Subscriptions and `wiki.changed`, SSE `/events`, the web UI, the Telegram delivery adapter,
   loop protection.
3. Files through the blob store (`upload`, attachments, large request-log arguments), webhook
   delivery to people.
4. `vulcan hub channel`, the Claude Code channel shim, and its permission relay.
5. Local access and wake triggers: `[hub.remote]` and `--remote` for `vulcan hub` and the hub
   tools of a local stdio `vulcan mcp`; leased agent webhooks; delayed posts; reminders for
   agents.

## 14. Testing

- **Store contract suite:** the same tests run against the local log and a PicoMQ fake that
  follows the 0.1.3 API, and against PicoMQ itself when `VULCAN_TEST_PICOMQ_URL` is set. They
  cover append and read, torn tails, dedupe by id, rebuild on identity change, and cursors past
  the tail.
- **Permission matrix:** profiles × addresses × topics.
- **Visibility:** no direct thread leaks.
- **Rate limits:** checked against real record times.
- **Idempotency keys.**
- **Unread count:** present on hub and non-hub results.
- **Golden `tools/list`** per built-in profile with the hub enabled and disabled.
- **Request log:** records for success, tool error, JSON-RPC error and cancellation, plus the
  64 KiB argument cap, kept arguments shown in full and pruned with their records.
