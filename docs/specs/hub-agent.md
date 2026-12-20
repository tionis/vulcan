# Hub agent: project overview, main chat, send-on, child grants, status

Status: **draft, revision 4** (2026-12-20), after two adversarial review passes on the spec
against the code at `91a85eb4` and Eric's decisions 11 to 14. Decided with Eric on 2026-12-19 from a design study that went through
two review passes. Builds on [hub-rethink.md](hub-rethink.md) and amends it and
[agent-hub.md](agent-hub.md) in the clauses listed in §11.1. Child grants (§7) need a security
review before code. Appendix A maps the review's findings to the changes.

This document specifies only what Vulcan provides. Which agent runs, where, on which model and
under which budget is the deployment's business and is not specified here.

It assumes the operator read view (branch `hub-bugfixes-a932`, commits 72d39998 and 0b1ef3cf:
an operator reads every direct thread plus the topics their profile reads, read-only), which
is under verification and lands on main
before HA1.

All examples in this document are invented.

## 1. Problem

A person who runs several agents through one hub wants to see the state of each project, talk
to one coordinating agent, have it or themselves start helpers for a side question or a piece
of wiki work, and see what every agent is doing. Today:

- An overview of projects cannot ask the hub "what is open per project".
- A message to the coordinating agent starts a new thread each time. There is no standing
  conversation.
- A reply by the addressee in a thread answers a `question` ask there (hub-attention §4.4), so
  a standing conversation that also carried asks would swallow answers.
- An agent cannot start a thread that the person, the agent and a helper can all post in: a
  direct thread has one addressee.
- Helpers on one shared grant share its caps, read each other's threads and cannot be revoked
  one by one.
- What agents are doing is kept by hand in a note. The hub has no record for it.
- A chat needs more than 12 agent posts an hour to a person, the limit for a whole grant.

## 2. Decisions (Eric, 2026-12-19)

1. **Vulcan runs no agent that acts.** The coordinating agent and its helpers are external
   agents with grants. Only the read-only assistant (hub-rethink §10) runs in the daemon.
2. **No extra security machinery around the coordinating agent.** It runs in a sandbox of the
   deployment's choosing with a shell and full tools. The hub keeps what it already enforces
   (§3.2). Residual risk, accepted: an agent turned by text it read can do whatever its grant
   and its sandbox's credentials allow.
3. **A chat is a hub thread.** One standing main chat per person and agent role.
4. **No asks in the main chat.** Asks go to Needs me in their own thread; the chat links to
   them.
5. **Side questions are helper agents**, not the assistant. The assistant gets no write tools.
6. **Start rules are conventions**, backed by the hub's stamped records, not by enforcement.
7. **Send-on** ("Send my message to…") is built before child grants, so that a helper can be
   started from the main chat with the person's own words.
8. **Child grants** (HB) come before the assistant (H6).
9. **A project overview** is generated outside Vulcan. Vulcan provides the per-project figures
   (§4) and agent status (§8).
10. The first deployment covers one vault.
11. **The overview query adds no authority** (2026-12-20). A generator that needs every thread
    runs as a person who is an operator, on the hub host, and may name and link what it
    reads. There is no `overview` capability. Eric: "Isolation information from agents only
    hurts us."
12. **`spawn` may confer more than the spawner holds** (2026-12-20). A template's profile may
    be wider than the spawner's own; `vulcan doctor` lists such templates (§7.1).
13. **Posts in a main chat are delivered at `silent`** (2026-12-20). They show without sound.
    Asks live in their own threads and keep their sound (§5.5).
14. Until HA2, which agent works on what is not the hub's to report; a deployment's overview
    takes it from task notes (`claimedBy`) and from notes agents write (2026-12-20).

## 3. Model

### 3.1 Roles of the pieces

| Piece | What it is to the hub |
|---|---|
| Coordinating agent | a grant holding a role (for example `@dispatcher`), named in `[hub] triage_roles` |
| Helper templates | roles a person posts to (for example `@ask`, `@look`), each held by the coordinating agent's grant and by the template's grant |
| Helper | a session of a template's grant; from HB a child grant that takes part in one thread |
| Main chat | one thread per person and role, marked at its start (§5) |
| Helper thread | an ordinary thread, started by the person's post to a template role, or from HB by the coordinating agent to the person |

The core names none of these roles. They are configuration.

### 3.2 What the hub enforces, unchanged

- An ask to `human:<name>` is answered only by that person, on a surface bound to them.
- A `permission` ask is Allow or Deny for one stated action, answered only by its person,
  readable only by the asker, the addressee and operators. It takes no default.
- A reaction never answers a `permission`, `decision`, `question` or `review` ask.
- The sender of every post is stamped. A person's post carries the surface it came through.
- Rate limits and caps per grant; every MCP call in the request log.

One existing rule needs care: **an ask to a role may be answered by any holder, agents
included** (hub-attention §4.1 rule 5). A role that holds both a person and an agent lets the
agent answer for the person. `permission` asks are not affected, since they go to a person
only. `vulcan doctor` reports such a role (HA1).

### 3.3 Conventions for agents

These go into the bundled `agent-hub` skill. The hub does not enforce them.

- An approval is an answered ask. A sentence in a post ("approved above") is not one.
- A coordinating agent does not reword another agent's ask or a person's answer. Agents ask
  the person directly, in their own thread, and batch their own questions.
- In a main chat an agent asks nothing that needs a recorded answer. It starts an ask in its
  own thread and links it with `hub:<thread id>`.
- A helper's brief is the person's post where there is one. Text an agent adds is marked as a
  note.
- A start from the person's own post needs no approval. A helper with a shell whose brief an
  agent wrote is started after a `permission` ask that shows the brief. Read-only helpers and
  helpers started from a fixed-format event start freely within the deployment's caps.

### 3.4 Settings per profile

New per-profile settings do **not** go into a profile's `hub` field. Everything under
`permissions` is strict (`deny_unknown_fields`): one unknown key there makes an older Vulcan
reject the whole synced `.vulcan/config.toml`. Unknown keys under `[hub]` are dropped with a
diagnostic (`parse_partial_vulcan_config`). So the settings live in a `[hub]` table keyed by
profile name. The name is **the grant's own named profile, as stored on its token**, not one
of the profiles that only bound it. `HubCaller` carries no profile name today; it gains that
one name, filled where the caller is built from a grant. Callers without a grant (the CLI
under `--permissions`, a person) use the profile they run under.

```toml
[hub.grants.coordinator]         # applies to every grant whose profile is "coordinator"
human_posts_per_hour = 60        # HA1, §5.5
spawn = ["ask", "wiki-tasks"]    # HB, §7
```

`spawn` only widens what a grant may do, so an older reader that drops the table is merely
stricter. `human_posts_per_hour` may also be set lower than the hub-wide value; an older
reader then applies the hub-wide value, which is harmless. No release staggering is needed for this table, for `[hub.chats]`
or for `[hub.spawn]`. (hub-rethink's `incidents` capability has the same problem and should
move here too.)

## 4. Overview query (HA0, after H1a)

A deployment may generate a note with the state of each project. Vulcan does not generate
it. It answers one query.

`GET overview[?project=<name>][&limit=<n>]`,
`vulcan hub overview [--project <name>] [--limit <n>] --output json`.

REST and CLI only, also through `[hub.remote]`. No MCP tool: a generator is a program.

**Which projects.** Only projects (hub-rethink §4.2) with at least one open thread or pending
ask, plus one group `null` for threads without a project. `?project=` returns that one
project even when it is empty. From HA2 a project with a listed status row is returned too.

Per project:

| Field | Meaning |
|---|---|
| `threads_open` | open, non-archived threads |
| `needs` | per person: Needs me cards waiting on them. Single asks until H3, then single asks and groups (hub-rethink §6.3). |
| `waiting_on` | counts by principal, from hub-rethink §4.3. The task fallback (`claimedBy`, `owner`) applies only for task notes the caller may read; otherwise the thread waits on nobody. |
| `reports_no_owner` | `report` threads with no task and no post but the starter's |
| `incidents_open` | open `incident` threads |
| `last_post_at` | time of the newest post |
| `threads` | up to `limit` open threads (default 10, at most 100): id, title, type, who → whom, waiting on. Order: threads waiting on a person first, then newest post first. |
| `agents` | from HA2: the status rows of §8 for this project |

**Visibility.** Everything follows what the caller may read, counts included. An operator
reads every direct thread plus the topics their profile reads (the operator read view), and
the query uses the listing filter that includes that view. So an operator's overview covers
those. The
query adds no authority of its own and no capability. Of a `permission` ask it returns only
that it is pending and whom it waits on, to every caller.

What the figures reveal by design: who waits on whom, per project.

Task notes are **not** part of the query. A generator reads them from the vault with
`vulcan query`, under its own profile.

**Not in Vulcan:** the note itself, repository data, running sandboxes, and a status line an
agent writes per project. For the last the vault needs nothing new: one note per project with
properties is read with `vulcan query`.

## 5. Main chat (HA1)

### 5.1 Record

```toml
[hub.chats.eric]              # the person, as in [hub.humans]
with = "@dispatcher"          # a role the person may post to
```

- A thread exists only as its first post. `ThreadStart` gains **`main = {person, with}`**. It
  is written only by the hub's chat route, on the person's **first post** to their chat.
  Creation is lazy: there is no empty thread, and `GET chats/<person>` returns `null` until
  the first post.
- The thread is addressed to `with`. Its title is fixed by the hub: "Chat with `<with>`".
- `main` is a **reserved type name**. `[hub] thread_types` cannot list it and
  `thread.meta_set` never accepts it as `type`. A thread is shown with type `main` because
  its start carries `main`, not because of a metadata record.
- **Fold:** a thread is a main chat when its start carries `main`. If two starts carry the
  same `{person, with}`, the first in stream order wins; the later is an ordinary `chat`
  thread. The writer checks for an existing one under its lock, so this arises only from a
  foreign stream.
- **Read time:** a main thread whose `{person, with}` no longer matches `[hub.chats]` (the
  role changed, the person was renamed, the entry was removed) is shown and treated as an
  ordinary thread: it may be archived and resolved, and a new main chat starts on the next
  post. The writer's refusals of §5.2 still apply to it, so no ask can appear in it later.
- A thread that is the live main chat is shown **open and unarchived whatever earlier
  records say**. This covers a `with` that changes away and back, when the thread was resolved
  or archived while it was ordinary.
- A live main chat cannot be resolved or archived; `thread.task_set` and a `project` are
  refused on it.
- It sorts first under Threads. That is derived from the start, not a `pinned` record, and
  does not count toward the three pins per project.
- `vulcan doctor` reports a `[hub.chats]` entry whose `with` is not a role the person may
  post to, and two entries for one person.
- The hub has one writer per store, and an older index that ignores `main` sees an ordinary
  thread without asks. No `min_reader` step and no staggering are needed.

### 5.2 No asks

In a thread whose start carries `main` the writer refuses, from agents and from people:

- `ask` and `ask_group` on a post;
- `expects_reply`, including the compat path that turns such a post into a `question`;
- `choices`, and the legacy `answer` (choice tap) field.

The refusal names the rule and tells the caller to start a thread. A person's post there
answers nothing. The fold ignores an `ask` carried by a post in such a thread, so a foreign
stream cannot bring one in.

### 5.3 Reading a thread that never ends

A main chat grows without bound. `thread` returns it in pages, **newest first** for a main
chat, so an agent reads the last posts and stops. The web app loads the last 30 posts and
more on scroll.

### 5.4 Surfaces

- **Web:** from HA1 the main chat is the first row of Threads, on desktop and phone, and
  opens as a thread page. The dock (§9.1) comes with HA2.
- **Telegram:** `/chat <text>` posts into the person's main chat. A reply to one of its
  messages continues it, as for every thread. With several vaults the command asks which, as
  `/post` does.
- **CLI:** `vulcan hub chat [--as-human <name>] "<text>"`, `vulcan hub chat --read`.
- **MCP:** nothing new. The `thread` and `inbox` results carry `main: true` for the thread.
- **REST:** `GET chats/<person>` returns the thread id or `null`; `POST chats/<person>` posts
  and creates on the first post.

### 5.5 Limits and attention

- **Per-profile limit.** `[hub.grants.<profile>] human_posts_per_hour = <n>` replaces
  `[hub.limits] human_posts_per_hour` for every grant whose profile is that one, upward or
  downward. It is read where the limit is checked today. A child grant (§7) takes the value
  of its template's profile. `posts_per_hour` and `urgent_per_hour` stay hub-wide.
- **Every post in a main chat is delivered at `silent`** (hub-attention §5.1): Telegram
  without sound, ntfy priority 1, a badge on the web. This is a new first row of the default
  levels (hub-attention §5.2), ahead of "reply in a thread I started". It holds for a stale
  main chat too. A post with `priority = "high"` or `"urgent"` there is delivered at
  `silent` as well; something that must sound is an ask in its own thread, which keeps its
  level. A person's attention policy (S4) may raise the main chat to `notify`.
- In Telegram the posts arrive in the chat as silent messages, and in the chat's topic once
  topic mode exists (chat-interface §4.1).
- A main chat never appears in Needs me. It appears in Unread like any thread.

## 6. Send-on and `from` (HA1b)

### 6.1 Starting a helper by posting to a role

No new mechanism. A person posts to a role such as `@look`. The role's holders are woken.
The person is the thread's starter and can post in it; the template's grant holds the role
and can read and reply. The post is the brief, stamped with its surface.

Limit until HB: every session of a template's grant reads every thread addressed to that
template's role.

### 6.2 Send-on

So that a helper can be started from the main chat without retyping:

- An agent's post may carry `suggest_send = {post, to}`. `post` is a post by a person in the
  same thread; `to` is one role or topic. At most one per post.
- The hub renders a control under the agent's post with the fixed label **Send my message to
  `<address>`**, built by the hub from the configured address. No agent text is part of it.
  The control is shown only to the person who wrote `post`.
- A tap starts a **new thread to `to`, as that person, through the surface of the tap**. Its
  first post is the body of `post` unchanged, with its attachments, and it carries
  `from = {thread, post}`. The surface of the original post is read from `from.post`.
- **Which posts:** a person's ordinary post. Never a hub-authored answer post, and never a
  post inside an answer's retract window. A verdict cannot be sent on.
- **Checks.** The writer checks at post time that `post` is a person's post in that thread
  and that the person may post to `to`; these are early errors. **The tap checks again**,
  since the person's rights may have changed. The fold checks only what the stream holds: the
  named post is a person's post in the same thread.
- **Once.** No record marks a use. The control reads "Sent" and links the new thread when a
  thread exists whose start carries `from = {thread, post}`, is addressed to `to` and was
  started by that person. The writer refuses a second one under its lock. A rebuild gives the
  same answer.
- It is not an ask: no deadline, never in Needs me.
- Any agent in any thread may suggest sending a person's post on.

Surfaces: a button in the web app; an inline button in Telegram. Telegram buttons carry an
opaque token, and the token store expires. A button whose token is gone answers "Open in the
app". MCP: `post` gains `suggest_send`. CLI: `vulcan hub post --suggest-send <post>
--suggest-to <address>`, and for a person `vulcan hub send <post> <address>`, which needs no
suggestion and is bound by the same once rule.

### 6.3 Threads an agent starts, before HB

An agent that starts a helper on its own account starts the thread addressed to the
template's role. A person who is an operator reads it in the operator read view and cannot
post in it; another person cannot see it. So the agent posts a `hub:` link and one line in
the main chat, and what the helper needs from the person it sends as an ask or a post in a
direct thread to them. From HB such threads are addressed to the person (§7.4).

### 6.4 `from`

- A thread-starting post may carry `from = {thread, post?}`. It is part of the thread's start
  and never changes. Any creator may set it; the hub sets it for send-on.
- The writer does not check that the creator can read the named thread, and the fold could
  not repeat such a check. Instead the chip ("from Chat with @dispatcher") is rendered only
  for readers who may read the named thread, and is left out for others.
- The named thread lists such threads under ⋯ at read time, as "threads that name this one".
  The list holds only threads the reader can see. Nothing is written to the named thread.

## 7. Child grants (HB; needs a security review)

### 7.1 Templates

```toml
[hub.spawn.templates.ask]
profile  = "side-reader"      # a named permission profile
ttl      = "24h"              # hard end; at most 30 days
idle     = "2h"               # optional: end after this long without a post in its thread
max_live = 3                  # live child grants of this template

[hub.grants.coordinator]
spawn = ["ask", "wiki-tasks"]
```

- `spawn` lists the templates a profile's grants may spawn (§3.4). Default none.
- **`spawn` confers the authority of every listed template** (decision 12). A template's profile may be
  wider than the spawner's own (a coordinator that cannot write notes may spawn a wiki
  helper that can). That is the operator's choice in configuration. `vulcan doctor` lists
  each template that is wider than a profile allowed to spawn it.
- There is **no narrowing at spawn** (no per-start paths). A token stores a named profile and
  is checked against it on every call; narrowing one token would be new work in the
  authorization store. A deployment uses one template per wiki area.
- A child grant cannot spawn. At most 8 live children per parent.
- **`ttl` and `idle` are enforced by the hub host, not by the token's expiry.** A service
  token takes only a day preset or a last day (`resolve_grant_expiry`), so hour values do not
  pass there. The child's token is created with the shortest accepted expiry that covers
  `ttl`, and the daemon that owns the hub's timers (hub-attention §4.1 rule 4) revokes the
  child when `ttl` or `idle` is reached.

### 7.2 Spawn

`spawn {template, thread, label}`: an MCP tool listed only for grants with `spawn`;
`POST spawn`; `vulcan hub spawn`. It returns a bearer token once.

- It works only where a daemon hosts the hub: tokens live in the daemon's authorization
  store. In direct mode it is refused, as the assistant route is.
- `thread` must be a thread the spawner may post in: one visible to it **without the operator
  read view**. A person who is an operator cannot make a child a participant of a thread
  they can only read.
- The child is a service token for the template's profile: its own principal, caps, rate
  limits and read position. **Caps multiply:** each child has its own 5 open cards and its
  own posts per hour. That is the purpose; the per-parent limit of 8 bounds it.
- `label` follows the rules of session labels (agent-hub §3), is sanitized and is marked
  self-declared. The child is shown as `<label> (via <spawner's grant name>)`.
- Record: `grant.spawned {parent, child, template, thread, expires}`. It is informational
  apart from one effect in the fold (§7.3), and safe for an older index to skip: that index
  then does not show the thread to the child.

### 7.3 What a child sees and does

- The fold adds `grant:<child>` to the **participants** of `thread` when it applies
  `grant.spawned`. Visibility is the participants table, as for every thread; there is no
  second path.
- Beyond that thread, the template profile's `topics` and `address` apply unchanged. A
  template that should see one thread only sets `topics = "none"` and `address = []`.
- A child may start threads and make asks as far as its profile allows (`asks`, `address`,
  `ask_permission`), for example an ask to the person in a new thread.
- **Permission asks keep their rule.** Taking part in a thread does not reveal the body,
  scope or answer of another principal's `permission` ask in it. The child sees "a permission
  ask to `<addressee>`, `<state>`" (hub-attention §3.2).
- It holds no role.

### 7.4 Threads all three can post in

A spawner that may address the person starts a thread to `human:<name>` (optionally with
`from`), then spawns a child for it. The person is the addressee, the spawner the starter,
the child a participant: all three post. This replaces §6.3.

### 7.5 End of life

A child ends when the first of these happens:

- its thread is resolved, after a grace of 60 seconds so that a last post can land. A reopen
  inside the grace cancels the end;
- `idle` has passed without a post in its thread. **The idle clock does not run while the
  child has a pending ask to a person, in any thread**;
- `ttl` has passed;
- its parent is revoked; or the parent, or an operator, ends it (`POST spawn/<child>/end`,
  `vulcan hub spawn --end <child>`).

Ending a child **revokes its token and writes the existing `grant.revoked`**. Its pending
asks, in every thread, are then withdrawn with the existing reason "asker revoked", which
every index already accepts. There is no new lifecycle record. The reason for the end is kept
in the daemon's grant list.

A post by the person in the resolved thread reopens the thread. It does not revive the
child; the spawner may spawn again for the same thread.

### 7.6 Surfaces for a person

Settings → Connections lists live children under their parent, with template, thread, expiry
and **End**. It is an operator page.

### 7.7 For the review

Token handling at spawn (returned once, absent from logs and from the request log's
arguments); whether a child may be spawned for a main chat (proposed: no); the interaction
with `rebind`. That `spawn` may confer wider authority than the spawner holds is decided
(decision 12); the review checks only that the doctor listing is complete.

## 8. Agent status (HA2)

Most of it is automatic. Agents push little.

### 8.1 What the hub knows by itself

- **Last seen:** the time of a grant's, and a session's, last hub call. It is kept by the hub
  host outside the stream. Where an index has no such data (a device that only reads a shared
  stream), last seen is the time of the subject's newest record.
- **Children:** `grant.spawned` makes the child `working`, with its template, thread and the
  thread's project. Its `grant.revoked` makes it `ended`.
- **Waiting on** is derived from pending asks (hub-rethink §4.3). It is never a status.

### 8.2 What an agent or its runner may add

`status.set {subject, state, text?, project?, task?, thread?, by, expires}`

| Field | Rules |
|---|---|
| `subject` | a grant, or a session of a grant |
| `state` | `working`, `held`, `idle`, `ended`, `failed` |
| `text` | plain text, at most 80 characters, sanitized as titles |
| `project` | a project name (hub-rethink §4.2); unknown names are not stored |
| `task` | a task slug |
| `thread` | a thread id |
| `expires` | default and maximum 24 hours after the record |

- **Write a record only when a field changes.** There are no heartbeat records: last seen
  comes from §8.1. The writer drops a record equal to the subject's current one
  **only while the current one has more than half its life left**; after that it writes it,
  so a runner that repeats `working` keeps the row alive past 24 hours.
- Any grant with hub `post` access may set the status of any subject, so that a runner can
  mark an agent it supervises as `held` or `failed`. `by` is stamped, and surfaces show it
  when it differs from the subject. There is no separate capability.
- The fold keeps the latest record per subject. After `expires` the row shows no state, only
  last seen.
- **A subject need not be a grant and need not call the hub** (a sandbox a runner reports
  on). "Seen" is the later of the subject's last hub call and the last status record about
  it. Where the subject is not a grant, the rules of §8.3 use the grant of `by`.
- A child's `grant.revoked` sets `ended` only when its current state is not `failed`.
- A status is not a post: no unread, no wake, no reopening, not counted as a post. Rate
  limit: 60 per grant per hour.
- The record is safe for an older index to skip.

### 8.3 Who reads what

- Every hub reader sees a row's `subject`, `state`, `by` and times.
- `task` and `thread` are shown under the same checks as task and thread references
  (hub-attention §3.2): a title only to readers who may read the note or the thread.
- `text` and `project` are shown to readers who can see the row's `thread`. When the row
  names no thread, they are shown to the people the subject's grant may address, and to
  operators.

### 8.4 Listing and pruning

- A row is listed while its subject was seen in the last 7 days.
- `ended` and `failed` rows leave the list 24 hours after the record.
- `GET status?all=1` and `vulcan hub status --all` show the rest.

### 8.5 Rendering

- `state` is rendered by Vulcan as a word. It is chrome.
- `text` is agent text: shown quoted and attributed, never as a label, a button or a heading
  (chat-interface principle 5).
- A thread page shows, in one line under the header, the status of the subjects that posted
  in it: for a shared grant only the sessions that posted.
- Telegram shows no typing indicator.

### 8.6 Surfaces

- REST: `POST status`, `GET status[?project=][&all=1]`.
- CLI: `vulcan hub status set <state> [--subject …] [--text …] [--project …] [--task …]
  [--thread …]`, `vulcan hub status [--project <name>] [--all] --output json`.
- **MCP: none.** Status is set by runners, which have the CLI or REST, also through
  `[hub.remote]`. A model that needs the list asks its runner or reads the overview.
- **Telegram: `/agents`** is a built-in command. The bot renders the status rows the person
  may see, with what waits on them. No agent is involved, so it works when every agent is
  out of usage.
- Web: the Agents view (§9.2).

### 8.7 Stop

One control, no general mechanism. On a row of the Agents view and under `/agents`, **Stop**
posts the fixed text `stop <subject>` into the person's main chat, as the person, after a
confirmation. It exists only when the person has a main chat. What the chat's agent does
with it is the deployment's business. "Pause" is a line the person types.

## 9. UX

### 9.1 Chat dock (HA2)

A header control opens the person's main chat as a panel in the main column, or a sheet on a
phone, as the brief does.

```
┌ Wiki · Hub 2•                               vault ▾   Search   [Chat ●]    name ▾ ┐
│ [Needs me 2]  Unread •  Threads   Work   Activity                    + New   ⚙   │
├──────────────────────────────────────────┬───────────────────────────────────────┤
│ ▾ infra (2)                              │ Chat with @dispatcher        [Agents] │
│   Incident   Disk pressure on build-01   │ coordinator · working                 │
│              ops-agent → you · 1 h       ├───────────────────────────────────────┤
│ ▾ shop-app (2)                           │ you                             14:05 │
│ • Report     Cart total ignores the      │   why did the nightly build fail?     │
│              regional tax table          │                                       │
│              no owner · 4 d  [Make task] │ coordinator                     14:05 │
│ ▸ No project (3)                         │   That needs a look at the logs.      │
│                                          │   [Send my message to @look]          │
│                                          │                                       │
│                                          │ coordinator                     14:20 │
│                                          │   One question on the cache size is   │
│                                          │   in ▸ Nightly build failure.         │
│                                          ├───────────────────────────────────────┤
│                                          │ No asks in this chat.             ✕   │
│                                          │ [ Message…                 ]  [Send]  │
└──────────────────────────────────────────┴───────────────────────────────────────┘
```

- The dot on **Chat** means unread posts in the main chat. Numbers stay reserved for Needs me
  cards (hub-rethink §7.2).
- `▸ Nightly build failure` is a `hub:` reference chip (hub-rethink §4.5, H5; plain text
  before).
- The dock loads the last 30 posts.

### 9.2 Agents view (HA2)

A view on Threads, built from §8.

```
│ Search threads…                                          View: Agents ▾          │
├──────────────────────────────────────────────────────────────────────────────────┤
│ coordinator        idle       seen 14:02                   Chat                  │
│ build-agent        working    seen 14:10    shop-app       Task cart-tax-table   │
│   "tests for the tax table"                                              [Stop]  │
│ look-nightly       ended      14:11         shop-app       Nightly build failure │
│   via coordinator · template look                                                │
│ wiki-helper        working    seen 14:20    by coordinator Release notes page    │
│   waiting on you: review                                                 [Stop]  │
│ ops-agent                     seen 09:40                                         │
```

"waiting on you" is derived from pending asks. `ops-agent` has no live status record, so it
shows last seen only.

### 9.3 Telegram

With HA1 and HA1b:

```
 /chat why did the nightly build fail?
 coordinator                                           14:05
 ▎That needs a look at the logs.
 [ Send my message to @look ]   [ Open ↗ ]

 ✓ Started a thread with @look: "why did the nightly build fail?"
 side-look                                             14:11
 ▎The cache volume was full. Details in the note.
 [ Open ↗ ]
```

With HA2 (`/agents` is answered by the bot; helper names per child come with HB):

```
 /agents
 Agents
  coordinator   idle · seen 14:02
  build-agent   working · seen 14:10 · shop-app      [Stop]
  wiki-helper   working · waiting on you: review     [Stop]
  ops-agent     seen 09:40
```

- Agent text stays quoted and attributed. No button under an agent's post answers an ask;
  "Send my message to…" starts a thread and nothing else.
- Topic mode (chat-interface §4.1) is not part of this spec.

## 10. Slices

Every slice covers the web app, Telegram, the CLI with `--output json`, MCP, the REST API,
the `[hub.remote]` client, capabilities and stream format, tests, the bundled `agent-hub`
skill and the docs, except where a section leaves a surface out.

Order, with hub-rethink's slices: P, H1a, **HA0**, **HA1**, **HA1b**, H1b, H7, H2, H3,
**HB**, H4, **HA2**, H5, S4, H6, S5, S6.

| # | Slice | Acceptance |
|---|---|---|
| **HA0** | Overview query | REST and CLI only. Returns only projects with an open thread or pending ask, plus `null`; `?project=` returns a named empty project. Counts and `threads` cover exactly what the caller may read: a topic reader gets no count for a direct thread it is not in, an operator gets all. `limit` defaults to 10, is capped at 100, and the order is waiting-on-a-person first, then newest post. `waiting_on` uses the task fallback only for notes the caller may read. A `permission` ask contributes its count and addressee and nothing else. Works through `[hub.remote]`. |
| **HA1** | Main chat | A person's first chat post writes a start with `main = {person, with}` and the fixed title; `GET chats/<person>` is `null` before it. Concurrent first posts yield one main chat. `ask`, `ask_group`, `expects_reply`, `choices` and `answer` are refused there, from agents and people. A foreign stream with an ask in a main thread: the fold ignores the ask. A foreign stream with two main starts for one `{person, with}`: the first is the main chat, the second an ordinary thread. `thread_types` cannot list `main` and `meta_set` refuses it as a type. A live main chat refuses resolve, archive, `task_set` and `project`. After `with` changes, the old thread is ordinary (resolvable, archivable), still refuses asks, and the next post starts a new main chat; changed back, the old thread is the main chat again and shows open and unarchived even if it was resolved or archived meanwhile. The main chat sorts first without a `pinned` record. `thread` pages it newest first. `/chat` and `vulcan hub chat` post into it. An agent's reply there reaches the person without sound on Telegram and at ntfy priority 1, also when sent with `high` or `urgent`; an ask the same agent makes in another thread sounds as before. `[hub.grants.<profile>] human_posts_per_hour` overrides the hub-wide limit for grants of that profile, upward and downward; an older Vulcan loads the config with a diagnostic. `vulcan doctor` reports a role holding a person and an agent, a `with` the person may not post to, and two chats for one person. |
| **HA1b** | Send-on and `from` | `suggest_send` is refused for a post that is not a person's, for another thread's post, for a hub-authored answer post, for a post inside a retract window, and for an address the person may not post to. The control is shown only to that person and carries no agent text. A tap re-checks the person's right, starts a thread as that person through the tap's surface with the body and attachments unchanged, and records `from`. A second tap, and `vulcan hub send` for the same `{post, to}`, are refused; the control reads "Sent" after a rebuild too. A Telegram button whose token expired answers "Open in the app". The `from` chip is left out for readers who cannot read the named thread. |
| **HB** | Child grants | After the security review. A grant whose profile lacks the template in `[hub.grants.<profile>] spawn` is refused; so is every call in direct mode, and a spawn for a thread the caller sees only through the operator read view. A child is a participant of its thread from `grant.spawned` and sees no other thread beyond its profile's `topics` and `address`. In its thread it sees another principal's `permission` ask as "a permission ask to …" only. Its caps, limits and read position are its own. It ends on resolve (a reopen inside the grace cancels), on `idle` (not while it has a pending ask to a person in any thread), on `ttl` (hour values included, enforced by the hub host), on its parent's revocation and on an explicit end; the end writes `grant.revoked` and its asks in every thread are withdrawn as "asker revoked", also on an index that skipped `grant.spawned`. A child cannot spawn. `max_live` and the per-parent limit hold under concurrent spawns. A thread started to a person with a child lets the person, the spawner and the child post. The token appears in no log. `vulcan doctor` lists templates wider than a profile that may spawn them. Settings → Connections lists children with End. |
| **HA2** | Status, Agents view, dock | Last seen moves on any hub call and writes nothing to the stream. A spawned child shows `working` and, after its end, `ended`, with no `status.set` record. A `status.set` equal to the current one writes nothing while the current one has more than half its life left, and is written after that. A subject that never called the hub is listed from its status records, with `text` shown by the rules for the grant of `by`. A revoked child that was `failed` stays `failed`. The latest record per subject wins and survives a rebuild; after `expires` the row shows last seen only. `ended` and `failed` rows leave the list after 24 hours, unseen subjects after 7 days, and `all` shows them. A reader who cannot read a row's thread or task sees neither their titles nor `text` nor `project`. `text` is never rendered as chrome. A thread page shows status only for sessions that posted in it. `/agents` is rendered by the bot with no post to any agent. Stop posts `stop <subject>` into the person's main chat after a confirmation and is absent without one. `overview.agents` lists rows by project. The Agents view and the dock exist on desktop and phone; the dock loads the last 30 posts. |

## 11. Compatibility and migration

### 11.1 Clauses this spec amends

- agent-hub §4: a thread's start may carry `main` and `from`; a post may carry
  `suggest_send`.
- agent-hub §8 and §9: `[hub.grants.<profile>]` holds `human_posts_per_hour` and `spawn`; the
  limit on posts to people may be set per profile. The profile's `hub` field is unchanged.
- hub-rethink §4.1: `main` is a reserved type name.
- hub-attention §4.4: a reply answers nothing in a main chat.
- hub-attention §5.2: posts in a main chat are `silent`, as the first matching row.
- chat-interface §4: `/chat` and `/agents` as bot commands.

### 11.2 Format

- `status.set` and `grant.spawned` are safe for an older index to skip. `main`, `from` and
  `suggest_send` are fields an older reader ignores. Nothing here raises `min_reader`.
- `GET /hub/capabilities` gains the booleans `overview` (HA0), `chats` (HA1), `send_on`
  (HA1b), `spawn` (HB) and `status` (HA2).

## 12. Open items

1. The security review of child grants (§7.7).
2. The lifetime of the Telegram token behind a send-on button, and whether it can be made
   long enough that "Open in the app" is rare (§6.2).
3. Whether a per-project status note should become a bundled convention (a schema) once one
   deployment has used it.

## Appendix A. Review findings and changes

| Finding | Change |
|---|---|
| **C1** profile keys break older config readers | §3.4: settings in `[hub.grants.<profile>]`; the profile's `hub` field is untouched; staggering removed. |
| **C2** main chat has no record | §5.1: `ThreadStart.main = {person, with}`, lazy creation, fixed title, reserved type, first-wins fold, stale chat becomes ordinary, `task_set` and `project` refused, derived sort. Acceptance extended. |
| **M1** operator view | Preamble and §6.3 cite the operator read view and say what a non-operator sees. §4: an operator's overview follows from that view; no new authority. |
| **M2** child `paths` | Cut (§7.1); one template per area. |
| **M3** `grant.ended` | Cut; the end writes `grant.revoked` and uses "asker revoked" (§7.5). |
| **M4** child visibility and reach | §7.3: participants table, permission asks, topics and address per profile, asks elsewhere. §7.1: `spawn` confers the templates' authority, with a doctor listing. §7.2: daemon only, caps multiply. §7.5: idle clock covers asks in any thread. |
| **M5** status | §8: last seen from hub calls, automatic `working` and `ended` for children, read rule, pruning, records only on change with a 24-hour expiry, no MCP argument (CLI and REST). |
| **M6** HA1 too big | Split into HA0, HA1, HA1b (§10). The per-profile limit has §5.5; the doctor check has its reason in §3.2; the idempotency key is removed (it exists). |
| **M7** overview query | §4: active projects only, `tasks` cut, `limit` and order, what counts reveal, `waiting_on` fallback, "single asks until H3". The `overview` capability is cut: the query follows the caller's visibility, and a generator that needs all threads runs as an operator on the hub host. |
| **M8** shortcuts | Cut. `/agents` is a built-in over status rows (§8.6). One Stop control (§8.7). |
| **M9** `suggest_send` | §6.2: re-check at the tap, derived once rule shared with `vulcan hub send`, token expiry, excluded posts, one name ("Send my message to"; the feature is "send-on"), surface read from `from.post`. |
| **M10** slice order and mocks | §9.3 split by slice; `/agents` answered by the bot. §5.4 says where the main chat is between HA1 and HA2. §5.3 paging. |
| m1 hub-rethink §4.4 | Bullet and open item removed (aligned in 91a85eb4). |
| m2 hub-attention §10 item 2 | Removed here; added to hub-rethink §12.1. |
| m3 `supervise` | Cut (§8.2). |
| m4 who sets `from` | §6.4: any creator; no writer readability check; the chip is hidden instead. |
| m5 type `main` and older writers | §5.1: one writer per store; no staggering, no `min_reader`. |
| m6 `answer` field; a person's ask | §5.2. |
| m7 reply continues | §5.4: "as for every thread". |
| m8 sound budget | §5.5: main-chat posts are `silent` (decision 13). |
| m9 label | §7.2: sanitized, self-declared. |
| m10 grace | §7.5: a reopen cancels the end. |
| m11 person surface for HB | §7.6. |
| m12 status on thread pages | §8.5: only sessions that posted. |
| m13 capabilities fields | §11.2 lists five booleans. |
| m14 changesets item | Removed; it is in the setup list. |
| Open items 2–5 | 3, 4 and 5 removed; 2 reduced to the token's lifetime. |

Second pass:

| Point | Change |
|---|---|
| N1 spawn and the operator view | §7.2 and HB acceptance: the thread must be visible without the operator read view. |
| N2 equal records against expiry | §8.2 and HA2 acceptance: dropped only in the first half of the current record's life. |
| N3 main chat live again | §5.1 and HA1 acceptance: shown open and unarchived. |
| N4 operator wording | Preamble and §4: every direct thread plus the topics their profile reads; the listing filter with the view. |
| N5 subjects that never call the hub | §8.2: "seen" defined; the grant of `by` for non-grant subjects; `failed` survives a revoke. |
| N6 `[hub.grants.<profile>]` lookup | §3.4: the grant's own named profile; `HubCaller` gains the name; the widening sentence corrected. The table name is kept. |
| N7 `from` children | §6.4: filtered by the reader's visibility and labelled as naming this thread. |
| N8 template durations | §7.1: checked; service tokens take day presets or a last day only, so `ttl` and `idle` are enforced by the hub host's timers. |
