# Hub attention model: asks, subjects, notification-first delivery

Status: **draft, revision 3** (2026-12-17); S1 and S2 implemented (2026-12-18, see §11 for the
decisions S2 took where this text left room), after two first-round adversarial reviews
(model/semantics; UX/safety) and a second-round review of revision 2. Changes
[agent-hub.md](agent-hub.md) §4–§5 and §11 and replaces the rendering rules of
[chat-interface.md](chat-interface.md) §5; keeps the stream store, grants, permission profiles and
delivery plumbing. Evidence: [investigations/hub-use-cases.md](../investigations/hub-use-cases.md).

Decided with Eric (2026-12-17): the first thing a person sees is a **needs-me queue**; **work
items are vault task notes**; an ask may carry a **default that applies at its deadline, except a
permission request**, which always waits; Telegram becomes **notification-first**; the web wiki
and hub share one shell ([wiki-shell.md](wiki-shell.md)).

## 1. Problem

Real use (23 threads, 46 posts on Citadel's Grimoire hub, December 2026):

- One thread type plays seven roles: direct message, announcement, bug report, task timeline,
  handoff, approval prompt, incident. 15 of 23 threads are "open"; about 4 need anything.
- What needs a person is derived from post history (`expects_reply`, "no later post by a
  target"), so no surface can show it reliably, subscribe to it, or drop it when it is answered
  elsewhere. Asks for Eric arrive as prose batched by the dispatcher; answers are relayed by hand.
- The unit of work already exists: Grimoire's task notes. Threads named "Task <slug>" act as
  their unlinked timelines; status is copied by hand into four places.
- Incidents (automation alerts) have their own lifecycle but are threads by convention.
- Every surface shows bodies as plain text; Telegram cards have no subject, no link to the full
  context, and informational posts end with "Reply to this message", which reads as a request.
- Core rules know Telegram (reserved button words), mutes and quiet hours live in the bot, every
  push path polls, and visibility is keyed on grant keys, so a token rotation hid the
  dispatcher's own `@owner` thread from it.

## 2. Slices

Each slice stands alone and is reviewed adversarially before and after implementation.

1. **Post cards and context** (§7, marked *S1*): Markdown on the web and in Telegram, the new
   post card with sender, thread and an `Open` link, no fake reply hints, sign-in that returns to
   the deep link, persisted sessions, and the stream format record (§9.1).
2. **Asks** (§3–§4 without defaults, *S2*): implicit principals, ask records carried by posts,
   the five types, answer/retract/withdraw/forward/outcome, hard deadlines, the needs-me queue on
   the web and in Telegram, ask cards. Delivery levels use a fixed table (§5.2) and today's bot
   quiet hours and mutes.
3. **Task references and Work** (§6.1–§6.2, *S3*).
4. **Attention policy in core and defaults** (§4.3, §5, *S4*): levels, overrides, budgets, mutes
   and quiet hours moved out of the bot, and defaults with their clock records.
5. **Push instead of poll** (§8, *S5*).
6. **Incidents** (§6.3, *S6*).

Deferred, each needing its own design: field events derived from note changes, note subjects
with move tracking, "allow always", ask groups, per-subject read state, a hub digest, Telegram
topics per subject, an interactive Mini App.

## 3. Principals and visibility

### 3.1 Principals (S2)

Asks, visibility and ownership are keyed on a **principal**:

- Every grant key without a binding record is its own **implicit principal** (id derived from the
  key), so no existing record changes and no data migration is needed.
- An operator may bind a grant to an existing principal (`vulcan mcp connections rebind <grant>
  --to <grant or principal>`), recorded as `principal.bound`; the old grant must be revoked or
  named in the same command. `principal.unbound` reverses it. Rotating a service token
  (`vulcan mcp connections create-token --replace <old>`) is such a rebind, done in the same
  step as the revocation: the new grant id is allocated first and bound in the hub, then the
  device's grant store creates it and revokes the old grant in one mutation (a failure there
  unbinds and revokes the new id in the hub), and only then is the revocation recorded in the
  hub. A rebind moves the old grant's state to the new grant in the same append: thread read
  marks (`thread.read`, timed as the original marks and marked `carried`, so the hourly mark
  budget, which sums the counts of every grant acting as the principal, does not count them twice), then read positions (`position.set`, its own and its sessions'; positions merge by
  the higher one), then subscriptions (new ids) and live webhooks (re-registered for the new
  owner, the old ones removed). When the hub already knows the old grant as revoked, which
  dropped its positions, the new grant starts at the stream tail. Pending asks need no move:
  the "asker revoked" withdrawal applies only when no active grant acts as the asker's
  principal. Binding is operator-only; the
  consent page offers nothing of the kind. A name reused by another client never inherits
  anything.
- Fixed-name connections (`token@<device>`, `stdio@<device>`, `cli@<device>`) are keyed by name,
  as today; a device rename is a rebind like any other.
- Humans are principals keyed by their `[hub.humans.<name>]` config name.
- Shared grants (`sprites`) stay one principal; session labels are shown, not trusted. Caps and
  mutes therefore apply to the whole shared grant.

### 3.2 Visibility

- Threads and posts: unchanged; address decides visibility (agent-hub §8), and operators have a
  read-only view of every thread there.
- An **ask** follows its carrying post's visibility, except that the body, scope and answer of a
  `permission` ask are visible only to the asker, the addressee and operators; other readers of
  the thread see "a permission ask to <addressee>, <state>". On a hub with `open_reading`
  (agent-hub §8) nothing is hidden: every reader of the thread, agents included, sees the whole
  ask, its answer and its reasons, as the security audit of 2026-12-20 recommended for a hub of
  one person's own agents. Who may answer, forward or retract it does not change.
- A **task reference** shows the task's title only to readers whose profile can read the note;
  others see "a task note".
- Incidents are direct threads to their configured addressees (§6.3).

## 4. Asks (S2, defaults S4)

An ask is something a principal must answer. It is **carried by a post** (`post.ask`), so every
client that reads threads, the inbox or the feed sees it, including old ones (as a post).

| Field | Rules |
|---|---|
| `id` | the carrying post's id |
| `asker` | the post's stamped sender |
| `to` | `human:<name>`, `role:<name>`, or `grant:<name>` (`question` and `review` only); `permission` and `ack` require `human:`; the asker must be allowed to address it (`address`, as for posts) |
| `type` | `permission`, `decision`, `question`, `review`, `ack` |
| `title` | the post's title line: plain text, ≤ 120 chars, sanitized as thread titles |
| `body` | the post's body (Markdown) |
| `choices` | `decision` only: 2–4 labels, 1–40 chars, one line, unique ignoring case, sanitized |
| `scope` | `permission` only: `action` (≤ 500), `target` (≤ 200), `cost` (≤ 80), plain text, sanitized; newlines kept only in `action` |
| `deadline` | absolute time; default 7 days after creation, at most 30 days |
| `urgency` | the post's priority (`normal`, `high`, `urgent`; `urgent` needs today's capability) |
| `notify` | optional, one address the asker may post to; woken on settlement |
| `origin` | `mcp`, `cli`, `channel` (Claude Code relay), `web`, `telegram` |
| `default` | S4 (§4.3) |

Answer vocabularies:

| Type | Buttons | Text |
|---|---|---|
| `permission` | Allow, Deny | — |
| `decision` | one per choice | allowed: recorded as "other: <text>" |
| `question` | — | the answer |
| `review` | Approve, Changes requested | optional note with either |
| `ack` | Seen | — |

### 4.1 State machine

```
pending ──answer──▶ answered ──retract (≤ 5 s)──▶ (prior state)
   │ ▲
   │ └──unhold── held ◀──hold── pending        (S4; held also answerable)
   ├──deadline──▶ expired
   ├──withdraw──▶ withdrawn
   └──forward──▶ pending (new addressee)
```

1. **Transitions are stream records** `ask.answered`, `ask.retracted`, `ask.withdrawn`,
   `ask.expired`, `ask.forwarded`, `ask.outcome` (and in S4 `ask.held`, `ask.unheld`,
   `ask.clock_started`, `ask.defaulted`, `ask.reopened`). Each record names the state it
   leaves; the fold applies a record only if the ask is in that state, so of two concurrent
   answers the first in stream order wins and the other is reported to its sender ("Already
   answered: Allow, by you in the web app").
2. **Answers are hub-authored posts** in the ask's thread (`Answered “Allow”`, `Answered: <text>`)
   with `answer = {ask, choice?, text?}`, written for the person on whatever surface they used.
   Today's `answer` field (`Chose “x”`) becomes this.
3. **Retract:** within 5 seconds of an answer, the person who answered may retract it (Undo on
   every surface, text answers included); the ask returns to the state it left. The asker is
   woken only after the window closes; a deadline inside the window is postponed to its end.
4. **Timer owner:** deadlines (and in S4 defaults and reminders) are applied only by the daemon
   that hosts the vault's hub store (the one device whose config names `[hub.store]`, or the local
   daemon for a local store). `[hub.remote]` clients never apply them. Without a running daemon
   the next hub call on that device applies due transitions.
5. **Who may answer:** for `human:x`, person x on any surface bound to that human; for `role:r`
   or `grant:g`, any holder or that grant, agents included, never the asker itself. Answers by
   agents are shown as "answered by <agent>". A `permission` ask is answered only by its human.
6. **Withdraw** by the asker. If an answer exists and the asker did not act on it, it records
   `ask.outcome = not_applied` with a reason (e.g. "answered in the terminal: Deny"); surfaces
   show both.
7. **Liveness of `origin = channel` asks:** the channel shim's poll is a lease; after three missed
   intervals the host withdraws its pending asks ("session ended").
8. **Asker revoked:** its pending asks are withdrawn with reason "asker revoked", unless an
   active grant acts as the asker's principal (a rotated or rebound token), which settles them.
   **Thread resolved:** a pending ask in a thread its asker resolved after asking is withdrawn
   ("thread resolved"), however the resolve came: a post, a delayed post, a reply that answers
   an ask. Hub calls apply it as a due transition, so an ask an answer taken back leaves pending
   in the resolved thread is withdrawn too. The resolving post must be the asker's own: the same
   person, or a grant acting as the same principal (a rotated token included), and for an
   `origin = channel` ask the same session, so one session's resolve leaves another session's
   prompt alone. The withdrawal's `by` is the resolving post's sender. Other askers' asks stay
   pending, since resolving answers no one else's question. The withdrawal is a separate record
   written by the next hub call, not part of the resolving append: if a reopening post lands in
   between, the ask stays pending; the fold accepts it as any asker's withdrawal (it does not
   recheck the resolve), so a hub one record behind may still withdraw it. Both are accepted.
9. **Waking:** a settled ask (answered after the window, expired, withdrawn) wakes the asker and
   `notify`; `inbox` lists settled asks first.
   A withdrawal does not come back to whoever made it (`ask_withdraw`, or a resolve; the same
   person, or the same grant key and session): its inbox and unread count leave it out, and so
   does delivery, except to the session of an `origin = channel` ask, whose relay waits on its
   prompt. The asker's other sessions and grants, and `notify`, still hear of it.
10. **Forward:** the addressee may forward a pending ask to another address it may post to,
    keeping the id; a `permission` ask can only be forwarded to a human. The deadline, cap and
    `notify` carry over.
11. **Limits:** agents need the `asks` capability (granted by every built-in profile that has
    `hub` write today, so existing grants keep working); `permission` needs `ask_permission` (only
    `unrestricted` and profiles that add it). At most `[hub.limits] open_asks` (5 by default, 1
    to 100) non-settled asks per asker per addressee; more are refused with the count. Today's per-grant hourly caps apply to delivery.

### 4.2 Permission asks

A permission ask asks to do one stated action. An Allow is valid for 15 minutes: if the asker has
not recorded an outcome by then, the host records `ask.outcome = lapsed` and cards show "Allow
lapsed"; acting later needs a new ask. Permission asks never take a default. The Claude Code
permission relay produces permission asks (`origin = channel`); its `yes <id>` text protocol stays
until the shim and the hub host both support asks (§9.2). "Allow always" is deferred.

### 4.3 Defaults (S4)

A default lets an agent go on when the person does not answer. A defaulted answer is not consent.

- `default` (a choice label for `decision`, a text for `question`) needs the `ask_default`
  capability (only `unrestricted` has it), and is refused on `permission`, `review` and `ack`.
  The agent skill states that an action needing consent must be a permission ask.
- **Clock:** a default can apply only after the host has written `ask.clock_started {at,
  adapter}`, which it does when an adapter reports a **notifying** delivery to the addressee
  (Telegram with sound, ntfy priority ≥ 3; web never counts). At that moment the host computes
  `due_at` once, from the configuration it has then: at least one hour of the addressee's
  non-quiet time after `at`, and not after the deadline. `ask.defaulted {due_at}` is accepted by
  the fold only after `clock_started` and when no answer or hold precedes it; no index recomputes
  quiet hours. An ask whose clock never started expires at its deadline without defaulting.
- Deliveries suppressed by quiet hours, mutes or the budget are re-sent with sound when that ends,
  so the clock can start.
- 30 minutes before `due_at` the addressee gets a notifying reminder (budget-exempt).
- **Hold:** `⏸ Hold` (any surface) or a reply (§4.4) moves the ask to `held`: no default applies;
  the deadline moves to 7 days later; `Unhold` returns it to `pending` with a new clock.
- **Reopen:** within 24 hours after `defaulted`, the addressee may reopen it: a new `pending` ask
  state without default and with a fresh 7-day deadline; the asker is woken with "reopened by
  <person>".
- Surfaces render the default as chrome ("⏱ applies “Index resolver” at 17:05 unless you
  answer"); Needs me keeps "Applied by default (24 h)" with Reopen.

### 4.4 Replies

"Reply" means a post by the addressee in the ask's thread on any surface (a Telegram reply to the
ask card, the web composer under the ask, MCP `post` to the thread).

| Ask type | Effect of a reply |
|---|---|
| `question` | answers it (with Undo) |
| `decision` | posts the text; holds it if it has a default (S4); the person answers with a button or "Answer with this text" |
| `permission`, `review`, `ack` | posts the text; no state change |

## 5. Attention (fixed table S2; policy S4)

### 5.1 Levels

| Level | Telegram | ntfy | Web |
|---|---|---|---|
| `alert` | sound; passes quiet hours | priority 5 | badge + browser notification |
| `notify` | sound | priority 3 | badge |
| `silent` | no sound | priority 1 | badge |
| `feed` | nothing | nothing | listed in Activity |

### 5.2 Default levels (first matching row wins)

| Record | Level |
|---|---|
| `permission` ask to me | `notify` (`alert` if `urgent`) |
| other ask to me | `notify` (`alert` if `urgent`); `ack`: `silent` |
| default reminder (S4) | `notify` |
| incident firing first time or severity raised (S6) | `notify`; `critical`: `alert` |
| reply in a thread I started or posted in; post addressed to me | `notify` |
| post in a thread I subscribed to | `silent` |
| progress, done, agent-to-agent talk, incident updates and resolves | `feed` |

### 5.3 Policy (S4)

- **Static policy** in vault config, `[hub.humans.<name>.attention]`: overrides by kind, project
  or sender, applied mute-thread → sender → project → kind; overrides only lower levels, except an
  explicit `raise` list (to `notify` at most). Permission asks can never be lowered below
  `notify`. Older Vulcan versions reject unknown keys in `[hub.humans.*]`, so this table ships
  one release after the version that accepts it.
- **Quiet hours and time zone** stay device-local (per bot user, as today, plus web and ntfy
  equivalents); only `alert` passes them.
- **Taps** (`🔕 1 h` on a sender, muting a thread) are stream records (`attention.muted {target,
  until}`), so every surface honours them.
- **Budget:** at most 6 sounding messages per 10 minutes per person across adapters (a record
  counts once); beyond that messages are sent silent, and one "N more need you" message is sent
  when the window ends. `alert`, permission asks and default reminders are exempt.
- **Incidents:** per-source cap 10 per hour, refire within 30 minutes silent, incidents of one
  source within 2 minutes grouped into one card; `critical` passes quiet hours at most 3 times an
  hour per source.

### 5.4 Agents

Inbox membership is unchanged (agent-hub §5). Only push wakes (channel, wake webhooks, doorbells)
narrow to: an ask to the agent, its role or grant; its own ask settled; a post addressed to it; a
post in a thread it started. This removes the loop where every post woke the dispatcher.

## 6. Work items and incidents

### 6.1 Task identity (S3)

A task note's identity is its slug: the value of the property named by `[tasknotes]
id_property` (default `id`), else its filename stem. `task_create` writes the property with the
slug of the new note; it is ordinary content, user-visible like an issue number. `vulcan doctor`
lists notes without it as information only and never writes it. References resolve by property,
then by stem. Uniqueness is checked where possible (`task_create`, doctor) and otherwise at
reference time: an ambiguous reference is shown as such and refused for new references.

### 6.2 Task references and Work (S3)

- A thread may carry `task = "<slug>"`, set at creation or later by its starter, an operator,
  or anyone who posted in the thread before, so an earlier poster or an addressee who replied
  may move the reference too; being addressed without posting is not enough
  (`thread.task_set` record). `vulcan task thread <slug>` lists the referencing
  threads and opens the newest.
- A reference to a slug that does not exist yet (a clone created the note but has not synced) is
  shown as "task note not yet synced"; after 7 days without the note, as missing.
- **Project** is an opaque string from a configured property (`[hub] project_property`); a
  wikilink value displays as the target's title, sanitized and cut to 24 characters.
- **Work** (web) lists task notes through the query engine (filters: project, status, owner,
  `needs`, tags; saved per human), with a "needs me" marker and open/closed counts. The **item
  page** shows the rendered note and the referencing threads with their asks.
- `vulcan task log <slug> "<text>"` / MCP `task_log` appends a dated line to `## Log` through the
  normal write path: the first top-level `## Log` the parser sees (not one in a code block,
  block quote or list item), at the end of its own content, above any `###` subsection; a code
  fence the section leaves open does not take the line. `--post` posts it to the task's thread
  after the write succeeds. An answered `decision` on a task thread offers "Add to Log".
- `task_create --from-thread <id>` promotes a conversation; unresolved `bug` threads never go idle.

### 6.3 Incidents (S6)

An automation with the `incidents` capability opens an incident (`source`, `key`, `severity`:
`info`, `warning`, `critical`) addressed to configured humans or roles; a repeat with the same
pair updates it. States: `firing`, `acknowledged` (by a person; re-notifies after 4 hours if still
firing), `resolved` (by the automation, or stale after `[hub] incident_stale_hours`, default 24).
A refire within the cooldown reopens it; later, a new incident. Rendered with `🚨`.

## 7. Rendering

### 7.1 Principles

- Rendering is not trusting. **Chrome** (badges, sender, deadlines, state, buttons) comes from
  validated fields; everything authored by an agent or taken from the vault (titles, bodies,
  project names, task titles, choice labels, scope, session labels) is sanitized and rendered in
  delimited places with length caps.
- Agent or vault text never produces buttons, badges or links that act.

### 7.2 Telegram cards

**Post card (S1):**

```
💬 hub-sprite · grimoire                                     ← sender grant + vault, bold
Thread: Task blob-store-validation                           ← kind word + title ≤ 60
┃ Validation passed on two of three backends.                ← body: one expandable quote
┃ The S3 run needs a token…
[Open ↗]                                                     ← URL button, if public_url
```

- Line 1: badge, the sender's grant name (server-stamped) and session label in italics, the vault.
  From S3 the project follows the vault (sanitized, ≤ 24 characters).
- Line 2: `Thread:` (S3: `Task:` for a task reference) and the title, sanitized, leading emoji
  stripped, cut at 60 characters.
- Body: the whole body in one expandable blockquote when it fits; otherwise cut at a paragraph
  boundary with "… continues in the app".
- No reply hint. Buttons on post cards: `Open ↗`, and today's Mute and Remind me; Resolve and
  Reopen move to the app. A reply to a post card posts to its thread, as today.
- `expects_reply` posts keep today's "❓ Reply to this message to answer." and choice buttons until
  S2 turns them into asks.

**Ask card (S2):**

```
🔐 Permission · grimoire · claude@citadel (session 3f2a)    ← chrome
Thread: Deploy resolver fix                                   ← chrome
ACTION  git push origin main                                  ← pre, never cut
TARGET  forge.example:eric/vulcan
┃ Allow pushing the resolver fix?                             ← title + body, expandable quote
┃ Tests pass locally; CI needs the branch…
asked 2 min ago · waits for you · until 24 Dec                ← chrome
[✅ Allow]
[⛔ Deny]
[⏰ Snooze 1 h] [Open ↗]
```

- Badges: `🔐 Permission`, `🔀 Decision`, `❓ Question`, `👀 Review`, `☑️ Ack`. Posts never carry
  them.
- Scope in `pre`, never cut. Title and choices are always whole; buttons may sit over a cut body,
  which says "… continues in the app".
- One choice per row (`→ label`). `⏰ Snooze 1 h` re-sends the card in an hour (no state change);
  `🔕 1 h` (S4) mutes the sender's non-permission asks and is not shown on permission cards;
  `⏸ Hold` (S4) on asks with a default.
- Settled: the card is edited to one line (`✅ Allow · you, via web, 14:02 — Thread: …`,
  `↩ Withdrawn: session ended`, `⌛ Expired`, `Allow lapsed`), buttons removed. A tap on a settled
  ask answers with a toast of the recorded state.
- **Needs me in the chat:** one pinned message per chat, edited in place ("Needs me (3)") with a
  button per ask that re-sends its card at the bottom; `/asks` does the same; unpinned when empty.
  An ask pending for 12 hours is re-sent once. The bot keeps ask → (chat, message ids) for edits.
- **Detail:** `[hub.humans.<name>.attention] telegram_detail = "full" | "title" | "minimal"`
  (S4), default `full`. Below `full`, permission cards carry only Deny and Open.

**Markdown → entities (S1):** bold, italic, strikethrough, code, pre, `text_link`; headings
bold; lists `•`/numbers with indentation for nesting; checkboxes `☐`/`☑`; quotes and callouts as
`▎`-prefixed lines inside the quote; tables "table, N rows"; images and embeds `🖼 name`; math as
code; footnotes inline in brackets; rules as `———`; raw HTML as text. Never `parse_mode`. Entities
are clipped on UTF-16 boundaries without splitting one; if the Bot API rejects a nesting or the
entity count, the card is resent with formatting dropped, never lost. Link previews off; the
zero-width rule against bot commands stays; bare `@names` and `#tags` in agent text are broken
with a zero-width joiner so Telegram does not link them.

**Links (S1):** a link is a `text_link` entity followed by its host in ASCII as plain text
(`docs (github.com)`); punycode hosts are kept and marked ⚠; userinfo dropped; bidi and zero-width
characters stripped; only http(s). Own-origin links are kept only for `/app/` routes. `[[Note]]`
links become app links when `public_url` exists, plain text otherwise.

### 7.3 Web

- Post and ask bodies render through the wiki pipeline in fragment mode, sanitized (S1 uses the
  current renderer's fragment mode; the shell spec replaces it).
- **Needs me** (default hub page, S2): pending asks to me, sorted by deadline then urgency then
  age; count in the tab title; inline controls per type; full scope for permission asks; Undo for
  5 seconds after answering.
- **Work** and the item page (S3), **Incidents** (S6), **Activity** (posts and ask transitions by
  thread), **Threads**. Admin pages move under Settings. On phones a top switch: Wiki · Needs me
  (n) · Work.

### 7.4 Deep links and sign-in (S1)

- Routes: `/app/<vault>/hub/t/<thread id>`, `/app/<vault>/hub/post/<id>`; S2
  `/app/<vault>/hub/ask/<id>`; S3 `/app/<vault>/work/<slug>`.
- Links are built from the listener's `public_url`; without one, or not https, cards carry no Open
  button. If Telegram refuses a button URL, the card is resent without it.
- Sign-in keeps a return path: a same-origin path starting with `<endpoint>/app/`, without `//`,
  `\` or control characters, at most 2 KiB, carried through the IndieAuth `state`; the fragment
  is restored client-side.
- Web sessions persist across daemon restarts: stored hashed in the daemon's state database,
  30 days sliding, listed and revocable in Settings. No sign-in token is ever put in a URL.

## 8. Push instead of poll (S5)

The hub index publishes state events (`ask.*`, `post.created`, `thread.changed`, `incident.*`,
`attention.*`) on an in-process broadcast; SSE `/events`, the Telegram and webhook adapters and
the channel shim subscribe to it. For remote stores a long-poll on the stream (agent-hub §7,
not yet built) is added; polling stays as fallback. Telegram edits are throttled per chat and
honour `retry_after`.

## 9. Agents, compatibility and migration

### 9.1 Stream format (S1)

S1 adds a `hub.format` record with `min_reader`. An index that reads a `hub.format` whose
`min_reader` exceeds its own version refuses to serve the hub ("hub stream needs Vulcan ≥ x")
instead of skipping records. A record that does not parse refuses the hub the same way. A writer
announces its format with its first write to a stream, and again whenever the store has trimmed
past the last `hub.format` record (its first retained sequence is beyond it), so an index rebuilt
from what a trimming store still holds learns the format too. Versions before S1 cannot honour it and show asks as plain posts;
the first ask is written only by hubs whose stream already carries the record, one release after
S1.

### 9.2 Tools and compatibility (S2)

- New MCP tools: `ask`, `ask_withdraw`, `ask_forward`, `ask_outcome`; `answer` (people); S3
  `task_log`. `post` keeps `thread`/`topic`/`to` and gains `task` (S3).
- CLI: `vulcan hub ask`, `vulcan hub asks`, `vulcan hub answer <ask> <choice|text>` (on a remote
  hub as the signed-in CLI human, as `hub answer` today), `vulcan task log`, `vulcan task thread`.
- `GET /hub/capabilities` returns `{format, asks, defaults, incidents}`.
- **Compat:** a post with `expects_reply` to a human or role creates a `question` ask (with
  `choices`: a `decision`) carried by itself, without the capability check or the cap; a later
  post in the thread by its addressee answers it. The old form stays until the request log shows
  no use for 30 days. The channel shim probes capabilities and uses permission asks when present,
  `yes <id>` otherwise.
- **Migration** (host only, once, records derived from source ids): open `expects_reply` posts
  with a human or role target and no later reply become asks with a deadline 7 days after the
  migration; bot mutes become `attention.muted` records (S4); thread titles `Task <slug>` matching
  a task get the reference (S3).
- The `agent-hub` skill is rewritten with S2; Grimoire's dispatcher conventions are updated on
  the Grimoire side.

## 10. Settled questions

1. **Scope (Eric, 2026-12-17):** one hub per vault; the daemon adds a read-only "Needs me (all
   vaults)" page, and the Telegram pinned message counts across the vaults the bot serves.
2. **Standup (Eric, 2026-12-17):** the dispatcher keeps a shorter daily summary post at `feed`
   level and forwards asks as real asks (`ask_forward`) instead of retelling them.

## 11. Implementation notes (S2)

(S3 notes follow the S2 notes below.)

Decisions taken where the text left room, safest reading first:

- **Rebinding** (`vulcan mcp connections rebind <new> --to <old> [--revoke-old]`) takes connection
  ids of one wiki, resolves to the old grant's own principal, and refuses unless the old grant is
  revoked (or `--revoke-old` revokes it); `unbind` reverses it. Revoking a connection writes
  `grant.revoked` to the vault's hub, and the daemon copies revocations made elsewhere, so the
  asker-revoked withdrawal (§4.1 rule 8) applies.
- **Who answers:** a permission ask only by its person through the web app, Telegram or a Home
  Assistant press (`docs/design/notifications.md` §5.4), never the CLI or email; asks to `grant:` only for `question` and `review`; people may ask without the capability or
  the cap; scheduled (`not_before`) asks are refused; forwarding to the asker is refused.
- **Compatibility:** an `expects_reply` post to a person or role becomes an ask whoever writes it;
  the legacy `answer` call maps onto the ask and gives the first answer back when the same person
  taps the same choice. The answer post's body is `Answered “<choice>”`.
- **Migration** runs incrementally from the last migrated position, with a deadline 7 days after
  it; record ids derive from the post, so the first record in the stream wins across devices.
  Posts older than 30 days, and a person's own post in a thread started for them, are left.
- **Trust boundary:** the stream store is the trust boundary: anything that may append to it (a
  second device on a shared PicoMQ stream, a process with the store's token, the local log's
  files) may write any record, `by` included. Readers still apply only transitions a hub writes,
  so a confused writer cannot settle an ask: an answer or forward only by someone acting for the
  addressee (the named person, for a permission ask through `web` or `telegram`; the named grant
  or one bound to its principal; for a role anyone, since role membership is configuration) and
  never by the asker's principal; a forward never to an address the ask has been with; a
  withdrawal or outcome only by the asker; an expiry only at or after the deadline; a lapse only
  15 minutes after an Allow; a host withdrawal only for a revoked asker or a channel ask past its
  lease; no outcome inside the retract window.
- **Retract window:** until it closes, the answer and its post are hidden from everyone but who
  gave it, in every read (the ask, `asks --mine`, the thread, inbox and feed): to the asker the
  ask is still pending, and its outcome and withdrawal are refused. A retract clears any outcome.
  Needs me keeps the answerer's card, with its Undo, until the window closes.
- **Timers:** hub calls apply due deadlines, lapses, revoked askers' withdrawals and the
  migration lazily (rule 4's "next hub call"), since their record ids derive from the ask and
  the state they leave (`<ask>.expired.<state position>`), so a call racing the daemon writes the
  same record and one that did not apply never blocks the next. Withdrawing a channel ask whose
  session ended is left to the hosting daemon alone.
- **Channel shim:** its lease is a stream record (`ask.lease`), written by its feed read at most
  once a minute while its session has pending channel asks, so every index, a rebuilt one
  included, knows the shim is alive; the hosting daemon withdraws its asks 180 seconds (three
  polls at the longest interval) after the latest lease; that withdrawal's id also names the
  lease it outlived, so one a racing renewal kept from applying is not written again. A channel
  ask's deadline is at most one hour, which bounds its leases. It relays an Allow only when no outcome is recorded yet and the hub accepts
  `applied`; a lapsed or refused Allow leaves the terminal prompt open. It falls back to `yes
  <id>` prompts only when the hub has no asks or the grant may not ask for permission, not on the
  cap. `ask.settled` for a channel ask reaches only the session that asked. `yes <id>` text
  verdicts apply only to prompts sent without an ask.
- **Origin:** callers may name only `channel`; every other origin follows from the caller's
  surface.
- **Forwarding** of a permission ask, like its answer and retract, only by its person through the
  web app or Telegram; the cap counts the asker's asks to the new addressee; an ask is never
  forwarded to an address it has been with. Who forwarded a permission ask still reads it whole,
  and the forward post says only "Forwarded a permission ask to <address>". A redacted ask shows
  no reasons.
- **Agent push:** subscription matches no longer wake agents; they stay in the inbox.
- **Telegram:** the person's settled cards are found by following each card's ask, since the
  person's feed carries `ask.settled` only for their own asks and those that notify them. A
  snoozed card shrinks to one line at once and the ask comes back as a reminder; a settled ask is
  not sent again. `/asks` sends the list unpinned.
- **Not built in S2:** the `feed` level of §5.2 (posts other than asks keep the bot's silent
  delivery), and `--dry-run` on `vulcan hub ask` and `vulcan hub answer`.

### S3

- **Who sees a reference:** the hub stores the slug alone; every read resolves it for its reader
  against the vault index. The note shows (title, path, status, project) only when every profile
  bounding the reader admits it (path and tag rules, policy hooks); anyone else sees `{"state":
  "hidden"}` ("a task note"), with no slug, also for a slug no note has, so the difference
  between hidden and missing tells a restricted reader nothing. A thread's list of referencing
  threads, `work` and Telegram's `Task:` line follow the same rule. A connection known only by its
  read paths (a webhook caller) is refused whenever those mention tags, and reads no task note
  when a profile of the caller who registered it has a policy hook (`policy_hook` on the
  webhook record), since the doorbell cannot run the hook.
- **Who may set one:** only a reader of the note. A caller may name a slug only when every note
  with it is one they may read; a slug no note has is accepted only from a reader of the whole
  vault. Both refusals read alike ("no task note you may read has the slug"), so they tell a
  restricted caller nothing. **Ambiguity** (several notes, all readable) is refused with their
  paths. The hub stamps the reference with `note`, a fingerprint of the path of the note the
  setter could read then; the reference is **vetted** only while the slug still names exactly
  that note, so a planted decoy deleted later, or a note moved elsewhere, leaves it unvetted
  until someone who may set it names the slug again (writing a new record although the slug is
  unchanged). A slug no note has yet and the migration's references are not vetted.
- **Slugs** are one set: a note's slug is its `id` property when that can be a slug, else its
  file stem, and a property match and a stem match on the same slug make it ambiguous, so adding
  an `id` elsewhere never takes over a note known by its stem. An `id` that cannot be a slug (a
  path, more than 120 characters, a fraction, an integer past 2^53) falls back to the stem;
  `doctor` lists such notes (`unusable_ids`) and notes with no usable slug at all.
- **`thread.task_set`** applies when `by` is a participant key with a post in the thread before
  the record (a post, not an address: an addressee counts only once they replied),
  `operator:human:<name>` (trusted as written: roles are device configuration the fold does not
  read, and anyone who may append to the stream is trusted with all of it), or
  `hub` (the migration) only for record id `<thread>.task`, a thread started before the stream's
  migration marker, and while the thread has no reference. Writers check the same first and
  write `by` as the participant key that matched. So the starter, an operator, **and anyone who
  posted in the thread earlier**, including an addressee who replied, may move the reference;
  being addressed without posting is not enough. A reply with `task` moves the reference only for
  those: its record precedes its post, which would otherwise count as the sender's first post. A
  reply naming the slug the thread already has, from someone who may not set it, posts without
  touching the reference.
- **Format:** the `task` field of a thread start and the new record are ignored by older readers,
  which show the thread without a reference; the stream format stays 2.
- **Migration:** once per stream. Its first run appends a `hub.migration` record
  (`thread_tasks`); only threads started before the first such marker are migrated, so a thread
  titled `Task <slug>` today never gets a reference from its title, also after a rebuild. A
  stream whose first retained sequence is past 0 never runs it: once trimming may have taken
  the marker, nothing tells whether it ran. Such a
  thread without a reference gets one when exactly one task note has the slug; the record id
  derives from the thread.
- **Slugs on create:** `task_create` writes the stem (cut to fit), or the stem with `-2`, `-3`, …
  when another task note already has it. An explicit `id` field must be a slug no other task
  note has, refused otherwise without naming a note. A slug is one line of at most 120
  characters, without `/` or `\`. Uniqueness is among all task notes, so a writer who may not
  read a note learns that its slug is taken (a `-2` suffix, or the refusal); uniquifying among
  readable notes only would let that writer make the owner's references ambiguous instead.
- **Project** shows a wikilink's alias, else its target's file name, never the target note's
  title, so the label reveals nothing the reader could not see in the task note itself.
- **Log line:** `- YYYY-MM-DD: <text>`, appended after the last line of the own content of the
  note's first level-2 `Log` heading as the parser sees it (any case, ATX or setext; not one
  inside frontmatter, a code block, a block quote or a list item), so above any `###`
  subsection, and before a code fence the section leaves open; created at the end when missing,
  in the note's own line endings. "Add to Log"
  backslash-escapes the words an agent chose (the ask's title and choice, and a typed answer), so
  the line adds no tag, link, inline field or HTML; the parser treats `\#tag` as text, as
  Obsidian does (an odd run of backslashes escapes; `\\#tag` is a tag).
- **Log posts:** `--post` posts `Log: <text>` only to a thread whose reference is vetted, so note
  content goes only where a reader of the note pointed. Unnamed, it goes to the one such thread
  the caller has a post in (a thread merely addressed to them does not count); any other case
  (several of the caller's, or only threads others pointed) needs the thread named (`--thread`,
  MCP and API `thread`) and is refused before anything is written, with each candidate's
  audience listed. The target is picked again after the write. The result names
  the post's audience (the thread's topic and participants). When no thread qualifies, or the post
  fails, the line stays written and the result says why (`post_skipped`). Over the hub API only
  declared people may log, checked against every bounding profile's read and write rules, and the
  write is indexed and auto-committed as CLI and MCP writes are; agents use `task_log`.
- **`task_create from_thread`** makes the note, then sets the reference; a refused reference
  leaves the note and reports `thread_skipped`.
- **Work** reads the task-note index directly within the reader's universe rather than through a
  saved query; an item page reads `GET <vault>/work/<slug>` (several readable notes with the slug
  are listed as ambiguous). Filters are saved in the browser per vault and signed-in subject, as
  the palette's recent pages are; a visitor who is not signed in keeps none. `needs` is the hub's marker
  (asks waiting for the reader on referencing threads).
- **Telegram** cards keep the thread's title and add `Task: <title>` under it when the reader may
  read the note.
- **Not built in S3:** "unresolved `bug` threads never go idle" (S4's idle rule), task references
  on Telegram ask cards, and setting a thread's task from the web app. A webhook caller is known by
  its read paths alone, so a profile with a policy hook but `read = "all"` counts as reading
  everything there (doorbells carry positions only).
