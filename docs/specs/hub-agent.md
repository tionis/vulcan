# Hub agent: project overview, main chat, send-on, helpers, status

Status: **draft, revision 5** (2026-12-20). Revision 4 followed two adversarial review passes
on the spec against the code at `91a85eb4` and Eric's decisions 11 to 14; revision 5 drops child
grants for helpers as sessions (§7, decision 15). Decided with Eric on 2026-12-19 from a design
study that went through two review passes. Builds on [hub-rethink.md](hub-rethink.md) and amends
it and [agent-hub.md](agent-hub.md) in the clauses listed in §11.1. Appendix A maps the review's
findings to the changes.

This document specifies only what Vulcan provides. Which agent runs, where, on which model and
under which budget is the deployment's business and is not specified here.

It assumes the operator read view (branch `hub-bugfixes-a932`, commits 72d39998 and 0b1ef3cf:
an operator reads every direct thread plus the topics their profile reads, read-only), which
is under verification and lands on main
before HA1.

Three changes from the security audit of 2026-12-20, approved by Eric, are built and specified
elsewhere: **open thread reading** (recommendation 2: `[hub] open_reading = true` gives every
grant the operator's read-only view of every direct thread; agent-hub §8), **unredacted
permission asks for readers** on such a hub (recommendation 7: who may answer is unchanged;
hub-attention §3.2) and **configurable caps** (recommendation 6: `[hub.limits] open_asks`,
`pending_timers` and `min_timer_delay_minutes`). §3.2 and §7 depend on them.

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
- Helpers on one shared grant share its caps and cannot be ended one by one from the hub.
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
7. **Send-on** ("Send my message to…") is built, so that a helper can be started from the main
   chat with the person's own words.
8. *(Withdrawn 2026-12-20 with child grants; decision 15.)*
9. **A project overview** is generated outside Vulcan. Vulcan provides the per-project figures
   (§4) and agent status (§8).
10. The first deployment covers one vault.
11. **The overview query adds no authority** (2026-12-20). A generator that needs every thread
    runs as a person who is an operator, on the hub host, or, on a hub with `open_reading`, as
    any grant, and may name and link what it reads. There is no `overview` capability. Eric: "Isolation information from agents only
    hurts us."
12. *(Withdrawn 2026-12-20 with child grants; decision 15.)*
13. **Posts in a main chat are delivered at `silent`** (2026-12-20). They show without sound.
    Asks live in their own threads and keep their sound (§5.5).
14. Until HA2, which agent works on what is not the hub's to report; a deployment's overview
    takes it from task notes (`claimedBy`) and from notes agents write (2026-12-20).
15. **Helpers are sessions, not child grants** (2026-12-20, from the security audit of that
    day, recommendation 4). A helper is a session label on a shared token, with its own thread,
    ended by ending the session (§7). Child grants, the `spawn` tool and their security review
    are dropped. Eric approved the audit: "Isolation information from agents only hurts us."

## 3. Model

### 3.1 Roles of the pieces

| Piece | What it is to the hub |
|---|---|
| Coordinating agent | a grant holding a role (for example `@dispatcher`), named in `[hub] triage_roles` |
| Helper templates | roles a person posts to (for example `@ask`, `@look`), each held by the coordinating agent's grant and by the template's grant |
| Helper | a session of a template's grant or of the coordinating agent's grant, with a thread of its own (§7) |
| Main chat | one thread per person and role, marked at its start (§5) |
| Helper thread | an ordinary thread, started by the person's post to a template role, or by the helper to the person (§7.2) |

The core names none of these roles. They are configuration.

### 3.2 What the hub enforces, unchanged

- An ask to `human:<name>` is answered only by that person, on a surface bound to them.
- A `permission` ask is Allow or Deny for one stated action, answered only by its person. It
  takes no default. Only the asker, the addressee and operators read its body, scope and
  answer, except on a hub with `open_reading`, where every reader of the thread does
  (recommendation 7 of the audit).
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

None are needed now: the per-profile `human_posts_per_hour` this section once introduced is
dropped, since a hub whose agents chat with people raises `[hub.limits] human_posts_per_hour`
(and `posts_per_hour`, `urgent_per_hour`) in its config instead (recommendation 5 of the audit;
the limits are per grant, so a shared token's helpers share them). Should a per-profile setting
be needed later, these rules hold.

New per-profile settings do **not** go into a profile's `hub` field. Everything under
`permissions` is strict (`deny_unknown_fields`): one unknown key there makes an older Vulcan
reject the whole synced `.vulcan/config.toml`. Unknown keys under `[hub]` are dropped with a
diagnostic (`parse_partial_vulcan_config`). So the settings live in a `[hub]` table keyed by
profile name. The name is **the grant's own named profile, as stored on its token**, not one
of the profiles that only bound it. `HubCaller` carries no profile name today; it gains that
one name, filled where the caller is built from a grant. Callers without a grant (the CLI
under `--permissions`, a person) use the profile they run under.

An older reader drops such a table, so a setting there must be harmless to ignore. No release
staggering is needed for `[hub.chats]`. (hub-rethink's `incidents` capability has the same
problem and should move here too.)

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
those, and on a hub with `open_reading` every grant's does, since every grant has that view.
The query adds no authority of its own and no capability. A `permission` ask is counted like
any ask; its title is listed as the caller sees it, which is "A permission ask to …" for a
caller who is not its asker, its addressee or an operator, unless the hub has `open_reading`.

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

- **Limits.** A main chat counts against the grant's `[hub.limits] human_posts_per_hour`, which
  a deployment with a chatting agent raises in config (12 by default is tight); there is no
  per-profile override (§3.4). All helpers on a grant share it (§7.4).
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

Every session of the template's grant reads the thread, and posts in it (§7.2).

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

### 6.3 Threads an agent starts

An agent that starts a helper on its own account has the helper start its thread addressed to
the person, so the person can post in it (§7.2). Only where the helper's profile may not
address the person does the thread go to the template's role; the person then reads it
read-only (the operator read view, or open thread reading), and what the helper needs from
them it sends as an ask or as a post in a direct thread to them.

### 6.4 `from`

- A thread-starting post may carry `from = {thread, post?}`. It is part of the thread's start
  and never changes. Any creator may set it; the hub sets it for send-on.
- The writer does not check that the creator can read the named thread, and the fold could
  not repeat such a check. Instead the chip ("from Chat with @dispatcher") is rendered only
  for readers who may read the named thread, and is left out for others. On a hub with
  `open_reading` every grant and operator reads every direct thread, so there the check only
  matters for people who are not operators and for topics outside a reader's profile.
- The named thread lists such threads under ⋯ at read time, as "threads that name this one".
  The list holds only threads the reader can see. Nothing is written to the named thread.

## 7. Helpers as sessions

Revision 5 (2026-12-20) drops child grants (decision 15). A helper is a session label on a
grant that already exists. It needs no token, record or tool of its own.

### 7.1 What a helper is

- A helper is a **session of a grant** (agent-hub §3): the template's grant, when a person
  posts to a template role such as `@look` (§6.1), or the coordinating agent's own grant. The
  deployment's runner starts it with that grant's token and a label, for example
  `look-nightly`.
- Its posts and asks are stamped with the grant and the session. Surfaces show it as
  `<label> (<grant>)`, the label marked self-declared. It can be addressed as
  `session:<label>/<grant>`.
- **What it reads.** On a hub with `open_reading` (security audit of 2026-12-20,
  recommendation 2: every grant gets the operator's read-only view of every direct thread), a
  helper reads every thread. Without the setting it reads what its grant reads.
- **What it does.** It posts where its grant may post, and asks as far as its grant's profile
  allows (`asks`, `address`, `ask_permission`).
- **Permission asks.** On a hub with `open_reading`, which also leaves permission asks
  unredacted for readers (recommendation 7), a helper sees the body, scope and answer of another
  principal's `permission` ask. Who may answer is unchanged (§3.2).

### 7.2 Its own thread

Each helper works in one thread of its own:

- **Started by a person:** the person's post to the template role (§6.1). The person and every
  session of the template's grant post there.
- **Started by an agent:** the helper starts the thread itself, addressed to the person
  (`human:<name>`) when its profile may address them, with `from` naming the main chat (§6.4).
  The person is the addressee and every session of the helper's grant is the starter, so both
  post. The coordinating agent posts a `hub:` link and one line in the main chat.
- When the coordinating agent should post in the helper's thread too, the runner starts the
  helper on the coordinating agent's own grant. A helper on another grant is read by the
  coordinating agent through open thread reading but not posted to, since that view is
  read-only.

This replaces the three-party thread of revision 4 (a person, a spawner and a child, all
posting).

### 7.3 End

- A helper ends when its runner ends the session. The hub has nothing to revoke: the token
  stays with the grant's other sessions.
- Before it stops, the helper resolves its thread, which withdraws its own pending asks there
  (hub-rethink §4.4), and withdraws any it has in other threads. A runner that stops a helper
  does both for it, calling as the same grant and session.
- The runner sets the helper's status to `ended` (§8.2).
- A person ends a helper with Stop (§8.7), which asks the chat's agent to end the session.
- Revoking the grant ends every session on it at once.

Accepted: the hub alone cannot cut off one helper on a shared token; only its runner can.

### 7.4 Caps and limits

The sessions of a grant share its caps: posts per hour, posts to people per hour, urgent
posts, open asks per addressee (`[hub.limits] open_asks`, 5 by default) and waiting timers
(`pending_timers`, 5 by default, each at least `min_timer_delay_minutes` ahead). A hub whose
helpers share one token raises them in config, as it raises the limit on posts to people
(§5.5), which also applies to the grant, so to all its helpers together.

If shared caps still bite, caps per session follow: open asks and timers counted per
`(grant, session)`. Labels are self-declared, so such a cap bounds a mistake, not an agent
that picks new labels; for a person's own agents that is enough.

### 7.5 What still needs Vulcan support

| Need | Where | State |
|---|---|---|
| Every own agent reads every thread | audit recommendation 2 | built: `[hub] open_reading` |
| Permission asks readable by every reader | audit recommendation 7 | built, with `open_reading` |
| Open-ask and timer caps as settings | audit recommendation 6 | built: `[hub.limits]` |
| Re-approving connections a widened profile voided | audit, §2.4 | built: `vulcan mcp connections reapprove` |
| "Send my message to…", to start a helper from the main chat in the person's words | §6.2 | HA1b |
| Status rows for sessions, and Stop | §8 | HA2 |
| The helper convention in the bundled `agent-hub` skill | §7.2, §7.3 | HA1b |
| Caps per session | §7.4 | only if shared caps bite |
| One call that withdraws a session's pending asks in every thread | §7.3 | only if runners need it (§12) |

### 7.6 Dropped: child grants

The revision 4 design is dropped: a token per helper, the `spawn` tool and route, templates
under `[hub.spawn]`, `spawn` lists per profile, `max_live`, 8 children per parent, the `ttl`
and `idle` clocks, the `grant.spawned` record, the doctor listing of wide templates, the
Connections listing with End, and their security review. Open thread reading covers what the
child's participant entry was for.

What a shared token cannot do, and child grants could: end one helper from the hub, and give
one helper its own caps. If one of those is needed later, for example a helper that runs with
a narrower profile in a vault other people read, child grants come back through Phase 17's
attenuable grants ([design document](../design_document.md) §4.3), not as a hub feature.

## 8. Agent status (HA2)

Most of it is automatic. Agents push little.

### 8.1 What the hub knows by itself

- **Last seen:** the time of a grant's, and a session's, last hub call. It is kept by the hub
  host outside the stream. Where an index has no such data (a device that only reads a shared
  stream), last seen is the time of the subject's newest record.
- **Sessions:** a helper is a session (§7), so its last seen is the session's. Its state comes
  from the records its runner sets (§8.2); the hub derives none.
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
- A status is not a post: no unread, no wake, no reopening, not counted as a post. Rate
  limit: 60 per grant per hour.
- The record is safe for an older index to skip.

### 8.3 Who reads what

- Every hub reader sees a row's `subject`, `state`, `by` and times.
- `task` and `thread` are shown under the same checks as task and thread references
  (hub-attention §3.2): a title only to readers who may read the note or the thread.
- `text` and `project` are shown to readers who can see the row's `thread`. When the row
  names no thread, they are shown to the people the subject's grant may address, and to
  operators. On a hub with `open_reading` they are shown to every reader: agents read every
  thread there anyway.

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
│   session of look                                                                │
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

With HA2 (`/agents` is answered by the bot; a helper is listed by its session label):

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

Order, with hub-rethink's slices: P, H1a, **HA0**, **HA1**, **HA1b**, H1b, H7, H2, H3, H4,
**HA2**, H5, S4, H6, S5, S6. Helpers (§7) are no slice of their own: what they need is in
HA1b, HA2 and the audit's code changes (§7.5).

| # | Slice | Acceptance |
|---|---|---|
| **HA0** | Overview query | REST and CLI only. Returns only projects with an open thread or pending ask, plus `null`; `?project=` returns a named empty project. Counts and `threads` cover exactly what the caller may read: a topic reader gets no count for a direct thread it is not in, an operator gets all. `limit` defaults to 10, is capped at 100, and the order is waiting-on-a-person first, then newest post. `waiting_on` uses the task fallback only for notes the caller may read. A `permission` ask is counted like any ask, its title as the caller sees it (whole on a hub with `open_reading`, where any grant's overview also covers every direct thread). Works through `[hub.remote]`. |
| **HA1** | Main chat | A person's first chat post writes a start with `main = {person, with}` and the fixed title; `GET chats/<person>` is `null` before it. Concurrent first posts yield one main chat. `ask`, `ask_group`, `expects_reply`, `choices` and `answer` are refused there, from agents and people. A foreign stream with an ask in a main thread: the fold ignores the ask. A foreign stream with two main starts for one `{person, with}`: the first is the main chat, the second an ordinary thread. `thread_types` cannot list `main` and `meta_set` refuses it as a type. A live main chat refuses resolve, archive, `task_set` and `project`. After `with` changes, the old thread is ordinary (resolvable, archivable), still refuses asks, and the next post starts a new main chat; changed back, the old thread is the main chat again and shows open and unarchived even if it was resolved or archived meanwhile. The main chat sorts first without a `pinned` record. `thread` pages it newest first. `/chat` and `vulcan hub chat` post into it. An agent's reply there reaches the person without sound on Telegram and at ntfy priority 1, also when sent with `high` or `urgent`; an ask the same agent makes in another thread sounds as before. `vulcan doctor` reports a role holding a person and an agent, a `with` the person may not post to, and two chats for one person. |
| **HA1b** | Send-on and `from` | `suggest_send` is refused for a post that is not a person's, for another thread's post, for a hub-authored answer post, for a post inside a retract window, and for an address the person may not post to. The control is shown only to that person and carries no agent text. A tap re-checks the person's right, starts a thread as that person through the tap's surface with the body and attachments unchanged, and records `from`. A second tap, and `vulcan hub send` for the same `{post, to}`, are refused; the control reads "Sent" after a rebuild too. A Telegram button whose token expired answers "Open in the app". The `from` chip is left out for readers who cannot read the named thread (on a hub with `open_reading`, only people who are no operators and topics outside a reader's profile). The `agent-hub` skill describes helpers as sessions: their own thread, started to the person where the profile allows, resolved and their asks withdrawn before the session ends (§7.2, §7.3). |
| **HA2** | Status, Agents view, dock | Last seen moves on any hub call and writes nothing to the stream. A helper's row is its session, shown as `<label> (<grant>)` with the state its runner set. A `status.set` equal to the current one writes nothing while the current one has more than half its life left, and is written after that. A subject that never called the hub is listed from its status records, with `text` shown by the rules for the grant of `by`. The latest record per subject wins and survives a rebuild; after `expires` the row shows last seen only. `ended` and `failed` rows leave the list after 24 hours, unseen subjects after 7 days, and `all` shows them. A reader who cannot read a row's thread or task sees neither their titles nor `text` nor `project`, except that `text` and `project` are shown to every reader on a hub with `open_reading`. `text` is never rendered as chrome. A thread page shows status only for sessions that posted in it. `/agents` is rendered by the bot with no post to any agent. Stop posts `stop <subject>` into the person's main chat after a confirmation and is absent without one. `overview.agents` lists rows by project. The Agents view and the dock exist on desktop and phone; the dock loads the last 30 posts. |

## 11. Compatibility and migration

### 11.1 Clauses this spec amends

- agent-hub §4: a thread's start may carry `main` and `from`; a post may carry
  `suggest_send`.
- hub-rethink §4.1: `main` is a reserved type name.
- hub-attention §4.4: a reply answers nothing in a main chat.
- hub-attention §5.2: posts in a main chat are `silent`, as the first matching row.
- chat-interface §4: `/chat` and `/agents` as bot commands.

### 11.2 Format

- `status.set` is safe for an older index to skip. `main`, `from` and
  `suggest_send` are fields an older reader ignores. Nothing here raises `min_reader`.
- `GET /hub/capabilities` gains the booleans `overview` (HA0), `chats` (HA1), `send_on`
  (HA1b) and `status` (HA2).

## 12. Open items

1. *(closed 2026-12-20: child grants dropped, so no security review; §7.6, decision 15.)*
2. The lifetime of the Telegram token behind a send-on button, and whether it can be made
   long enough that "Open in the app" is rare (§6.2).
3. Whether a per-project status note should become a bundled convention (a schema) once one
   deployment has used it.
4. Once a deployment has run helpers on shared grants: whether caps per session (§7.4) or one
   call that withdraws a session's pending asks in every thread (§7.3) are needed.

## Appendix A. Review findings and changes

Rows on child grants (M2, M3, M4's child parts, M5's automatic child states, m9, m10, m11, N1,
N8) describe revision 4 and are superseded by revision 5 (§7, decision 15).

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
