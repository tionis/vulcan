# Hub rethink: routing by class, ask groups, context, the assistant

Status: **draft, revision 4** (2026-12-20). Revision 3 (2026-12-19) followed two adversarial
review passes on the spec; revision 4 cuts the assistant's guards (§10.4, decision 17). Decided
with Eric on 2026-12-19 from a design study that went through two review passes. Amends [agent-hub.md](agent-hub.md) and
[hub-attention.md](hub-attention.md) in the clauses listed in §12.1; keeps the stream store,
grants, permission profiles, asks and delivery plumbing. Ask groups (§6) need **their own spec
review** before code. The assistant (§10) needs no separate security review (§10.4).

**Implemented:** H1a (thread metadata, §4, and §9.3's grouped Threads; 2026-12-20), in
`vulcan-app/src/hub/meta.rs` and hub index schema 18. §4.4 records where Eric's decisions of
2026-12-20 settled what this text left open.

All examples in this document are invented.

## 1. Problem

Use of one vault's hub over 13 days (aggregate figures; about 35 threads and 90 posts, under 3
threads a day):

- About half of the rows a person sees are direct threads. The list shows a title, a topic
  ("direct"), a state and a count: no project, no type, no sender.
- About 2 in 5 threads needed an answer from the person. Posts to the person are long (median
  first post about 1,900 characters); the person's replies are short (median about 20).
- Questions arrive in batches: 7 items in one standup, 12 in one review, each with a
  recommendation, answered by number in one post. The hub has no object for a batch.
- Standups and incident reports are sent as one `expects_reply` post, so they sit in Needs me
  as a single question that cannot be answered.
- Incident reports end in "fix ready, approve?" as prose. The approval is a reply in a thread.
- A short post without background was answered with "please explain". Length is not the
  problem; missing structure and missing links are.
- Bug and idea reports have no owner and no link to a fix. Several got no reply.
- Context can sit in a vault the reader's agent cannot read.
- One read position per reader; nine hub tabs; emoji as chrome.

## 2. Decisions (Eric, 2026-12-19)

Decisions 1 and 7 were recommended by Claude after Eric asked ("What would you recommend?";
"why not also do approval this way?"); he confirmed both on 2026-12-19.

1. **Model:** a thread's text stays in the hub store. Work and reports
   are vault task notes with their thread (hub-attention S3). Specs, results, standups and
   handoffs are notes, linked from posts as context. No forge is built inside the hub; no
   thread numbers, thread labels, saved views or thread board.
2. Bug reports about code become task notes ("Make task"). Forge links may follow later.
3. The stream store stays. A database rewrite is reconsidered only if the list of mutable
   thread features grows.
4. **Ask groups** are built, after their own spec review.
5. **Accept recommendations** exists in the web app only, after the full list was shown, with a
   confirmation that lists every answer. A recommendation is a label, never a preselection.
   Telegram offers Open only.
6. **An incident's fix approval is a `permission` ask** whose action names the branch and the
   commit.
7. **Reactions:** a person's 👍 or 👎 on an agent's post wakes that agent (confirmed).
   A reaction never answers a `permission`, `decision`, `question` or
   `review` ask. Reasons: it carries no action, target or commit; it has no lapse and no
   retract; it is easy to tap by accident; and it is ambiguous between "seen" and "yes", for
   the person and for the agent it wakes. One exception: a 👍 by the addressee settles an `ack`
   ask.
8. Ask defaults (hub-attention S4) stay as decided on 2026-12-17 and come after ask groups and
   read state.
9. Surfaces: Telegram serves single approvals; the web app serves batches and reading.
10. One hub per vault stays. Context from another vault travels as an attachment.
11. Length limits are hints only, and only on posts that reach a person.
12. Agents without note write access attach context; there is no vault folder they may create
    notes in.
13. Thread text is exported outside the vault for backup. No generated notes yet.
14. **Assistant:** daemon-side, a hosted provider with the key on the hub host, one vault at
    first, with read-only wiki tools under the reader's permissions (§10). It never prefills
    an answer in the first version. It may later grow into a wiki agent; that is not specified
    here.
15. Thread search comes before the assistant.
16. A clickable prototype is reviewed by Eric before the first slice. It is kept out of the
    repository when it holds real threads.
17. **The assistant keeps four guards** (2026-12-20, from the security audit of that day,
    recommendation 3): read-only, bound by the caller's profile, the provider host allow-list,
    and output only to the caller (§10.4). The other seven guards and the separate security
    review are dropped. Eric: "Isolation information from agents only hurts us."

## 3. Model: routing by class

| Class | Lives in | Features come from |
|---|---|---|
| What a person must answer | asks and ask groups in the hub store | Needs me, Telegram |
| Work and reports | task notes, each with its thread (S3) | the vault: properties, tags, search, backlinks, history, a board over status |
| Specs, results, standups, handoffs | notes, linked as context (§5) | the wiki |
| Talk | short threads with project, type and "who → whom" (§4) | a list grouped by project |

Rule: **an ask is answerable from its own fields** (title, choices, recommendation, scope).
Those are stamped and immutable. Context is background and may change; its state is recorded
(§5).

Conventions for agents. These go into the bundled `agent-hub` skill; the hub does not enforce
them:

- No daily standup (Eric, 2026-12-19): a morning thread that restates other threads only adds
  reading. A coordinating agent checks regularly but posts only when something needs the
  person: an ask, an ask group, or a short report with context links. A periodic summary, if
  one is wanted, is a note, never a thread.
- An incident's first post states the incident. A proposed fix is a `permission` ask with
  `scope.action = "merge <branch> at <commit>"` and `scope.target = "<repository>"`; the agent
  acts only on that commit and asks again after a new commit. The automation's profile needs
  `ask_permission`. S6 repeats this.
- A report is a thread of type `report` until someone makes a task from it.

## 4. Thread metadata (H1a)

### 4.1 Record

`thread.meta_set {thread, by, fields, as_triage?}`. `fields` holds any of the keys below; the
fold keeps the latest accepted value per key. `null` clears a key. A thread's task reference
stays S3's `thread.task_set`; `task` is not a key here.

| Key | Values | Fold accepts it from |
|---|---|---|
| `project` | a project name (§4.2) | the starter, an earlier poster, a person, `as_triage` |
| `type` | a value of `[hub] thread_types` | the same |
| `title` | as thread titles (agent-hub §4), sanitized | the starter, a person, `as_triage` |
| `archived` | bool | a person, `as_triage` |
| `pinned` | bool | a person, `as_triage` |

- **Fold checks are per key**, from the stream alone (as in hub-attention §11). "Earlier
  poster" is S3's rule: `by` has an earlier post in the thread; being addressed without
  posting is not enough. A key that fails its check is skipped; the record's other keys still
  apply.
- **Triage** is the roles in `[hub] triage_roles = ["<role>", …]` (default empty) plus
  operators. The core names no role of its own. Role and operator membership is
  configuration, so only the writing hub checks it and stamps `as_triage`, as for answers to a
  role.
- `[hub] thread_types` defaults to `["incident", "standup", "report", "handoff", "test",
  "chat"]`. **A thread without a `type` is `chat`.**
- An agent may set `incident` only with S6's `incidents` capability; until S6, only a person
  or triage may. This is checked by the writer only, since capabilities are configuration; the
  fold does not check it.
- Derived, never stored: a thread with a pending ask shows `ask`, one with a task shows `task`,
  in place of `chat`.
- `type` is a thread field. A post's `kind` (`[hub.kinds]`) stays a post field; on a `report`
  thread the first post's kind is shown as a tag.
- `pinned`: the thread sorts first in its project group and its topic list. At most 3 pinned
  threads per project; the writer refuses a fourth.
- `archived`: the thread leaves the default lists. A pending ask in it still shows in Needs
  me. **No record un-archives on a new post.** The fold derives it from stream order: a thread
  is archived while its latest accepted `archived: true` has no later post by anyone but the
  archiver. Such a post shows in Unread.
- Rate limit: 30 `thread.meta_set` records per grant per hour, checked by the writer.

**Surfaces.** `post` and `ask` accept `project` and `type` when they start a thread. Later
changes: `POST threads/<id>/meta` (`{"fields": {…}}`), `vulcan hub thread <id> --set
key=value` (`--dry-run`), and the new MCP tool `thread_set {thread, fields}`, which the tool
descriptions and the `agent-hub` skill list from H1a.

### 4.2 Projects

```toml
[hub.projects]
names = ["shop-app", "infra"]          # a list, and/or:
from  = "wiki/Projects/projects.toml"  # a TOML or YAML file in the vault
table = "project"                      # the table in it whose keys are the names
```

- The project names are `names` plus the keys of `table` in `from` (the top level when `table`
  is unset). Neither set: `project` is free text, sanitized, at most 24 characters.
- Names compare case-insensitively after trimming.
- With projects configured, an unknown `project` is **not stored**: the thread has no
  project, the call succeeds, and the result says so with up to 20 valid names. A missing
  `project` gets the same hint. The MCP instructions do not list the names.
- **With a task:** S3 reads the task's project from `[hub] project_property`, an opaque string
  or wikilink. The thread's shown project is the task's when the reader may read the task note
  **and** the value (a wikilink's target title or file stem) equals a project name. Otherwise
  it is the thread's own `project`. A `project` argument that differs from the task's is stored
  and the result says which one is shown.

### 4.3 Who → whom, Waiting on

Every list row and card shows the stamped sender (grant and session label) and the audience:
the addressed person, role or grant, or the topic. "direct" is never shown.

**Waiting on** is derived at read time: the addressee of the oldest pending ask in the thread;
else the task's `claimedBy` or `owner`, when the reader may read the task note; else nobody. A
`report` thread with no task and no post by anyone but its starter is shown as **no owner**.

### 4.4 Resolving with pending asks

- A `resolve` withdraws the resolver's own pending asks in the thread with reason "thread
  resolved" (hub-attention §4.1 rule 8). The withdrawals are written by the hub's due-records
  pass right after the resolve's append, not in the same append, with deterministic ids so a
  repeat writes nothing (Eric, 2026-12-20). The web control says how many it will withdraw
  before it resolves.
- Asks addressed to others are untouched by a resolve.
- A hub-authored answer post does not reopen a resolved thread. Only answers the hub composes
  (a tapped button, which sets no `resolve`) keep the thread resolved; a typed reply that
  answers an ask reopens it like any post (Eric, 2026-12-20).

### 4.5 References

- A thread is referenced as `hub:<thread id>`, relative to the vault of the note or post that
  holds it. Vault names are device-local, so the reference carries none. It is written as
  `[text](hub:<id>)` or `<hub:<id>>`.
- It renders as a chip with title and state for readers who may read the thread, as "a thread"
  for others, and as plain text in static publication.
- Needed changes (H5): the parser's link kinds; the link index, storing the raw and the
  resolved form; the sanitizer's scheme list; `vulcan doctor` (not a broken link; an unknown id
  is information); the LSP (go-to opens the app URL when a `public_url` exists); the
  publication gate.
- "Threads" on a note page and "Mentioned in" on a thread are **derived at read time** from the
  stream's context links (§5) and the vault's link index. No record is written for a mention.
- A task is referenced by its slug. A task going to `done` shows its threads as done at read
  time. Nothing is written to the stream.

## 5. Summary and context (H2; move-following in H5)

### 5.1 Fields

| Field | On | Rules |
|---|---|---|
| `summary` | `post` | plain text, at most 280 characters, sanitized as titles. Lists, cards and Telegram show it and fold the body behind it. |
| `context` | `post`, `ask` | at most 5 entries; each `{note, expected_hash?}` or `{attachment}` (a blob from `upload`) |
| `recommendation` | a `decision` ask or item | one of its choice labels |

- **Hint, not limit:** `[hub.hints] long_post_chars` (default 1200). A post that reaches a
  person, exceeds it and has no `summary` returns a hint in its result. Nothing is refused.
  Posts between agents get no hint.
- The app folds a post without a summary after `fold_lines` source lines (default 12).

### 5.2 Context entries

**Identity.** At post time the hub host records for each note entry: the link as written, the
resolved path, the content hash, the commit in a Git vault, and whether the note differed from
that commit (`dirty`). **The recorded path and hash are the entry's identity.**

- `expected_hash` differs from the host's note, or the host has no such note: the entry is
  stored and shown as "not yet on the hub host".
- **At read time** the hub looks at the recorded path:
  - same hash: unchanged;
  - another hash at that path: "changed since posted". With Git the history shows whether it
    is the same file; without Git a replacement cannot be told from an edit, and it shows as
    "changed since posted" too;
  - the path is gone (H5): the hub follows a move only when a note with the **recorded hash**
    exists, or Git reports a rename from the recorded commit. Otherwise "moved or missing";
  - a different note sits at the recorded path or carries the same name without either proof:
    "moved or missing — a different note now has this name". It is never shown as the context.
- `ask.answered` carries the hashes, at answer time, of the context entries of the ask's
  carrying post. Surfaces show "changed since you answered" from them.
- "changed since posted" links the note's history page. Without Git the time of the change is
  shown.
- Readability is checked at write and again at every read, against the note, not the path. A
  reader whose profile cannot read the note sees "a note".
- **Attachments:** the hub host must hold the blob. A Markdown or plain-text attachment of at
  most 256 KiB renders inline through the sanitized pipeline: nothing evaluated, DataviewJS
  off, no images, wikilinks as plain text (they would resolve against the wrong vault). Other
  types and larger files are downloads.

### 5.3 Couplings between stream and vault

| Coupling | Rule |
|---|---|
| Context link | §5.2 |
| Task done → thread done | derived at read time |
| A decision in the task note's `## Log` | manual "Add to Log" (S3). Not automatic. |
| Project on thread and task | §4.2 |
| Note ↔ thread references | derived at read time (§4.5) |
| "Waiting on a person" on the Work board | a marker on cards, not a column |

## 6. Ask groups (H3; needs its own spec review)

This section fixes what the decisions require. §6.5 lists what the group spec must settle.

### 6.1 Shape

A post may carry `ask_group = {title, deadline?, items[]}` with 2 to 12 items. Each item is an
ask of type `decision` or `question` with the id `<post id>#<n>`, a `title` (at most 120
characters), an optional `body` (at most 2,000 characters), `choices?`, `recommendation?` and
`confirm?`. The group is one card and one push.

### 6.2 State rules

Each item follows the state machine of hub-attention §4.1.

| Aspect | Per item | Per group |
|---|---|---|
| Answer | any subset at a time | — |
| Record | — | one `ask.answered` per answering action, with an action id and the list of items and answers. Per item the first in stream order wins. |
| Answer post | — | one hub-authored post per action |
| Retract (5 s) | — | by action id; undoes only the items that action won |
| Deadline, expiry | each pending item expires at the group's deadline | one deadline |
| Forward | — | the whole group, to a human only; pending items move, settled ones stay |
| Withdraw | by the asker (`ask_withdraw` with an item id) | by the asker (group id); all pending items |
| Outcome | `ask_outcome` with an item id | — |
| Asker woken | — | once per answering action, after its retract window, naming the items settled; and at the deadline |
| Default (S4) | **refused on group items in the first version** | — |
| Reply in the thread | answers nothing in a group (hub-attention §4.4 applies to single asks only) | — |
| Addressee | — | `human:` only |
| Types | `decision`, `question` | `permission` never; `review` and `ack` stay single asks |
| Delivery | — | one notifying delivery, one reminder |

### 6.3 Counts and caps

- **Needs me counts cards.** A group is 1 in the tab, the header, the tab title and the
  Telegram pinned list. The card says "12 questions".
- **Caps:** at most `[hub.limits] open_asks` (5 by default) open cards (single asks and groups
  together) per asker per addressee, as in S2; and at most 24 open items, a single ask counting as one item.

### 6.4 Accept recommendations

- A recommendation is shown as a label under its item. No control is preselected.
- The API has no accept-all verb. **Accept recommendations** is a web control that composes
  one answering action from the recommendations and sends the explicit list of items and
  answers the person confirmed. The store records exactly that list.
- The control is enabled when the item list is fully expanded (a state of the component, not
  scroll tracking). It opens a confirmation listing each item and the answer to be recorded.
- It leaves out items with `confirm: true` and items without a recommendation.
- Telegram cards for a group show the title, the item count and `Open`. No answer buttons.
- The CLI answers items one by one (`vulcan hub answer <item id> <choice|text>`).

### 6.5 Left to the ask-group spec

The exact record shapes and fold rules for an action that partly loses a race; redaction of
items in the retract window; item-level `notify`; how the compat path (`expects_reply`) treats
a post that also carries a group; Telegram reminders for partly answered groups; whether S4
defaults may later apply to group items, and if so only with a clock that starts when the list
was opened in the app (so that a timeout never accepts items the person did not see); and
the item id's `#`, which must be percent-encoded in REST paths and would read as a fragment
in app links.

## 7. Read state and Watching (H4)

### 7.1 What exists

The read-state fix (commit "Mark a thread read when it is opened", in review at the time of
writing) adds:

- the record `thread.read {reader, thread, position}`; a thread position only moves forward,
  and the index drops it once a `position.set` passes it;
- `POST threads/<id>/read` (`{"through"?}`), returning `{thread, position, unread}`; the web
  app calls it when a thread is opened;
- the inbox leaves out posts at or before the reader's thread position.

Agents may call the route too. It only narrows their inbox, so their loop (agent-hub §5) is
unaffected.

### 7.2 What H4 adds

- **Marking:** on open, as today, and again when a post arrives while the thread is shown.
- **Unit:** for a person, Unread counts **rows**: a thread with at least one post or settled
  ask for them after their thread position (or after their stream position when they have no
  thread position); and one row per path subscription with unread change events.
- **Subscription rows.** A row is marked read with `thread.read` whose `thread` is
  `sub:<subscription id>`. Three things follow:
  1. The fold already stores any string there and drops it when the stream position passes,
     and a ULID thread id cannot start with `sub:`; an index without H4 ignores the record.
  2. The writer needs a second path: it checks that the subscription belongs to the caller
     and takes the sequence of the newest matching event, where the thread path checks
     `visible_thread` and takes the thread's last sequence.
  3. The inbox filter needs its own clause for the `events` table; today it joins thread
     positions to posts only. An event that matches two subscriptions sits in two rows and is
     read in each separately. `thread.unread` does not apply to subscription rows.
- **One count.** The row count is returned by `summary`, the SSE unread event and the unread
  block on MCP results when the caller is a person. Agents' counts stay inbox items.
- **Mark unread:** `thread.unread {reader, thread, position}`, where `position` is the thread's
  newest position at that moment. The thread counts as unread until a `thread.read` for it at
  or after that position, or a `position.set` at or after it. `POST threads/<id>/unread`.
- **Done** in a row menu writes the same `thread.read` as opening does, without opening.
- **Mark all read** writes `position.set` to the tail, after a confirmation.
- **Telegram** marks read with `thread.read` per thread, no longer by moving the person's
  stream position, so it cannot clear marks on other threads.
- **Badge rule:** a number means Needs me cards (§6.3). Unread is a dot.
- **Watching** replaces the Subscriptions page: Participating (default), Watching, Ignoring,
  set on a thread, a project or a wiki page. H4 adds to subscriptions (agent-hub §11) a
  `projects` selector and a `mute` flag: a muted subscription removes its matches from Unread
  and from delivery, except asks to the person. When S4 lands, its `attention.muted` records
  replace the flag. Settings lists what is watched in plain sentences.
- CLI: `vulcan hub thread <id> --read|--unread`, `vulcan hub subscribe --project <name>
  [--mute]`.

## 8. Reactions and search (H5)

### 8.1 Reactions

- Record `reaction.set {post, emoji, by, remove?}`. It is not a `post.created`: it does not
  count toward post rate limits, reopen a thread, add to Unread, or make the reactor someone
  who has posted. Emoji: 👍 👎 👀 ✅ 🎉 ❓. `remove: true` takes one back; a repeated set is a
  no-op.
- MCP and REST: `post` accepts `reaction = {post, emoji, remove?}` in place of a body. Rate
  limit: 60 per grant per hour.
- **Refused** on a post that carries a pending `permission`, `decision`, `question` or
  `review` ask or an ask group, with the message "answer the ask". The app shows no reaction
  control there.
- A **person's** reaction is delivered to the post's sender's inbox; 👍 and 👎 wake the sender
  (hub-attention §5.4). Every such delivery carries the fixed text "A reaction is not an
  answer or a permission." An **agent's** reaction is shown and never delivered.
- 👍 by the addressee on an `ack` ask is its `Seen` answer, with the 5-second retract. Removing
  the reaction after the window leaves the ask answered.
- Telegram: a native reaction on a card maps to the same record where the Bot API reports it;
  to be verified before building.

### 8.2 Search

- The hub index gains a full-text table over thread titles, post summaries and post bodies.
- **Redacted text is indexed apart.** The body, scope and answer of a `permission` ask go into
  a second column that is searched only when the caller is the asker, the addressee or an
  operator, or for every reader of the thread on a hub with `open_reading`, where permission
  asks are not redacted (agent-hub §8, hub-attention §3.2). An answer is indexed after its
  retract window. Task titles are never indexed. Counts and snippets follow the same rule.
- Results are filtered by thread visibility (agent-hub §8) before ranking.
- Operators: `is:open|resolved|archived`, `is:ask`, `to:me`, `from:<grant>`,
  `project:<name>`, `type:<type>`, `task:<slug>`, `waiting:<name>`, in the wiki search grammar
  ([wiki-shell.md](wiki-shell.md) §6).
- Surfaces: the Threads search box, a Threads group in the palette, `vulcan hub search <query>
  --output json`, `GET threads/search?q=`, and MCP `search` with `scope: "threads"`, which
  needs hub `read` access; hub visibility applies in that scope, not the vault profile's paths.

## 9. Information architecture and visual direction

### 9.1 Pages

| Page | Holds |
|---|---|
| **Needs me** | pending asks and ask groups for the person; empty means done |
| **Unread** | rows as defined in §7.2 |
| **Threads** | every readable thread, grouped by project |
| **Work** | task notes with their threads (S3); a list, later a board over status |
| **Activity** | the feed (`feed` level, hub-attention §5.1) |
| **Settings** | Watching, Scheduled, Connections, Request log, Webhooks, Assistant |

The daemon's read-only "Needs me (all vaults)" page (hub-attention §10) stays. The phone switch
stays Wiki · Needs me (n) · Work.

### 9.2 Needs me

```
┌ Wiki · Hub 2•                                        vault ▾     Search    name ▾ ┐
│ [Needs me 2]  Unread •  Threads   Work   Activity                    + New   ⚙   │
├──────────────────────────────────────────────────────────────────────────────────┤
│ shop-app   Questions (5)           build-agent → you · 20 min ago · until 24 Dec │
│ Checkout review: 5 design questions                                              │
│ Context: Checkout review · Roadmap                               [Brief me]      │
│                                                                                  │
│  1  Guest checkout                    ( ) Allow        ( ) Require account       │
│     agent recommends: Allow                                                      │
│  2  Drop the legacy coupon format  ⚑ answer yourself   ( ) Yes   ( ) No          │
│     agent recommends: Yes                                                        │
│  …  3 more                                                         [Show all]    │
│                                                                                  │
│  [Answer selected]        [Accept recommendations…]                    [Open]    │
├──────────────────────────────────────────────────────────────────────────────────┤
│ infra   Incident · Permission      ops-agent → you · 13 min ago                  │
│ Disk pressure on build-01                                                        │
│ ACTION  merge agent/build-cache-limit at 4f2a9c1                                 │
│ TARGET  example/infra (main)                                                     │
│ Context: Incident write-up (changed since posted)                [Brief me]      │
│ [Allow]  [Deny]                                                        [Open]    │
└──────────────────────────────────────────────────────────────────────────────────┘
```

### 9.3 Threads

```
│ Search threads…   is:open                                View: By project ▾      │
├──────────────────────────────────────────────────────────────────────────────────┤
│ ▾ infra (2)                                                                      │
│   Incident   Disk pressure on build-01                                           │
│              ops-agent → you · waiting on you · 4 posts                    1 h   │
│ ▾ shop-app (2)                                                                   │
│ • Report     Cart total ignores the regional tax table                           │
│              review-session (web-client) → feedback · no owner             4 d   │
│              [Make task]                                                         │
│ ▸ No project (3)                                                                 │
```

- Default view: open threads grouped by project. Other views: Waiting on me, No owner, All.
- Row menu: Mark unread, Done, Rename, Set project, Archive (the last three as §4.1 allows).
- **Make task** runs `task_create --from-thread` (S3).
- **+ New:** To (default `[hub] default_address`, else none), Project, Title, What is to be
  done, Done when, Context (a note picker), and "Create a task note".

### 9.4 Thread page

```
│ ← Threads    shop-app · Report                                    Watching ▾  ⋯  │
│ Cart total ignores the regional tax table                         Open           │
│ review-session (web-client) → feedback · Task cart-tax-table · in progress       │
│ Context: Tax table findings (6 min) · 1 more                        [Brief me]   │
├──────────────────────────────────────────────────────────────────────────────────┤
│ Waiting on review-session: "Attach the failing order export" · 1 h               │
│                                                                                  │
│ review-session (web-client)                                             16:22    │
│   Totals are wrong for three regions. Findings and samples are in the note.      │
│   [Show full post]                                              👍 1             │
│                                                                                  │
│ [ Reply…                                                   ]  [Resolve]  [Send]  │
```

- One reading column at the wiki article's measure. No sidebar. Details (people, watchers,
  mentioned in) are behind ⋯.
- An ask for the reader is pinned under the header with its controls; other open asks are one
  line.
- With a task, the task note's body and status sit above the posts. This page and S3's item
  page are one component.
- The brief opens as a panel in the main column, or a sheet on a phone.

### 9.5 Phone

- Choices stack vertically.
- No bottom bar. A pinned ask collapses to one line while the reply box has focus.
- Done and Mark unread are in a row menu, not a swipe.

### 9.6 Visual direction

- **No emoji as chrome.** Type and state are words with a small bundled SVG icon set in the
  text colour. Emoji appear only as reactions.
- **One accent colour with one meaning:** needs you. Project chips are neutral outlines.
- Rows with hairlines. Only an ask the reader must answer is a card.
- The wiki shell's tokens, type scale and measure. A thread reads like a note.
- Two lines per row on desktop, three on a phone; meta text one step smaller in the muted
  token.
- Operator pages sit under Settings in the plain table style.

## 10. Assistant (H6)

### 10.1 What it does

On request it briefs one thread: what is asked, the options, the asking agent's
recommendation and its own read. The caller may then ask follow-up questions, for which it may
read more of the wiki. It is read-only. It does not draft answers or replies in the first
version; asked to, it declines.

### 10.2 Configuration

- Device (`daemon.toml`, `[assistant]`): provider, model, key, an allow-list of provider
  hosts, a daily token budget per person.
- Vault (`[assistant]`): `enabled` (default false); `profile`, a named permission profile
  (default the built-in `readonly`); `exclude` (path globs). A vault can only narrow the
  device's settings.
- **Effective reads** = the caller's profile ∩ the assistant profile, minus `exclude`: for a
  person their profile (`HubCaller::for_person`), for a grant its own. This holds for the
  bundle and for every tool. An operator's authority does not widen it.
- The provider call is made in the daemon. `vulcan-core` stays synchronous.

### 10.3 What it reads

**The first brief reads the bundle only.** The daemon assembles it; the model calls no tool:
the thread's posts and asks as the caller sees them, the context entries (notes, and Markdown
or plain-text attachments), the linked task note. Each within the effective reads. On a hub
with `open_reading` (open thread reading and unredacted permission asks, the security audit of
2026-12-20, recommendations 2 and 7), "as the caller sees them" includes the body, scope and
answer of a permission ask.

**Follow-up questions may use tools:** the MCP read tools `note_get`, `note_outline` and
`search`, run under the effective reads with `dataview_js = off` and nothing evaluated, and
`search` in keyword mode only, so that no text goes to an embedding provider. No other tool is
offered: no write, no hub call, no web fetch. `query` is not offered in the first version.
Tool results and the bundle are passed to the model as delimited, labelled data.

**Budget:** the device's daily token budget per person (a grant counts as one person). When
it is reached the brief says so.

### 10.4 Guards

Revision 4 (2026-12-20) cuts the eleven guards of revision 3 to those that protect people
other than the caller, plus read-only. Eric, approving the security audit: "Isolation
information from agents only hurts us."

1. **Read-only.** The tool set of §10.3 is the whole set. *Test:* the brief's tool list holds
   no write, hub or network tool, and a note with a `dataviewjs` block that writes a file is
   returned as raw Markdown; no file is written and no script runs.
2. **Bound by the caller's profile.** Every read, bundle and tools alike, goes through the
   effective reads of §10.2. This protects notes the caller may not read, such as another
   audience's pages in a vault people other than the owner read. *Test:* an excluded path and
   a path outside the caller's profile are absent from the bundle and refused by every tool,
   for an operator too.
3. **Provider hosts** come from the device's allow-list; a vault setting cannot add one. No
   other host is contacted (§10.3 excludes embedding search). This protects vault text,
   including text about other people, from leaving for a host the device owner did not choose.
   *Test:* a brief and a follow-up contact no host outside the list.
4. **Output goes only to the caller.** The brief route returns to the calling session; nothing
   is written to the stream or the vault. This protects readers whose profile is narrower than
   the caller's from seeing what the caller's profile let the assistant read.

What is kept without being a guard: the brief is rendered through the hub's existing sanitized
fragment pipeline; the Sources line (every note sent to the provider) is built by the daemon
from the bundle and its tool log, not written by the model; every brief and follow-up turn is
logged in the device's request log; the assistant never fills or changes an answer control.

Dropped from revision 3: the person-only start (any hub caller may ask for a brief), a tool set
apart from the MCP tools, the link rules beyond the sanitizer, the daemon-built Not read and
token lines, the missing "My read" on `permission` asks, the cache, and the brief hash on the
answer record. Without a cache there is nothing to delete on revoke.

**No separate security review.** Of the four guards, 2 and 4 protect other people, and 3
protects vault text from leaving for an unchosen host. Each reuses an existing mechanism
(permission profiles, the calling session) or adds one host list, and each has a test in H6's
acceptance; the slice gets the adversarial review every slice gets (§11).

Residual risk, stated plainly: a brief exists so that a person can decide without reading the
sources, so a biased brief can bias a decision. The guards limit what the assistant can reach
and make its sources visible; they do not make its judgement trustworthy.

Sending a brief to Telegram is a second egress of vault text. It is not in the first version
and needs its own opt-in.

### 10.5 UX

- `Brief me` on ask cards and the thread page. Never generated unasked.
- Sections written by the model: Asked, Options, Agent recommends, My read. Sections built by
  the daemon: Sources and the footer.
- Notes linked from posts but not in the bundle are listed under the Sources line with "add";
  adding one puts it into the bundle of a new brief.
- REST and CLI (`vulcan hub brief <thread> --output json`) serve grants and scripts. No MCP
  tool in the first version.

## 11. Slices

Every slice covers the web app, Telegram, the CLI with `--output json`, MCP, the REST API,
the `[hub.remote]` client, capabilities and stream format, tests, the bundled `agent-hub`
skill and the docs. Each is reviewed adversarially before and after implementation.

Order: P, H1a, H1b, H7, H2, H3, H4, H5, S4, H6, S5, S6.

| # | Slice | Acceptance |
|---|---|---|
| **P** | Prototype | Static pages for Needs me, Unread, Threads, a thread, Work, the brief and phone width; reviewed by Eric; changes folded into this spec. |
| **H1a** | Belongs-to: record and rows | `thread.meta_set` folds latest-per-key with the per-key checks of §4.1 and survives a rebuild: an agent that only posted cannot archive, pin or rename, and its record's other keys still apply. `post`/`ask` take `project` and `type`; later changes work over REST, CLI and `thread_set`, which the tool descriptions and the skill list. With projects configured an unknown project is not stored and returns a hint. A thread without a type is `chat`. An agent without the `incidents` capability is refused `incident` by the writer. Every row and card on web and Telegram shows project, type and who → whom; "direct" appears nowhere. A reader who cannot read the task note sees the thread's own project. Waiting on and no owner are derived. Threads is grouped by project; pinned sorts first; Make task works. A post by anyone but the archiver un-archives without a record. Resolve withdraws the resolver's own pending asks (§4.4), and the web control shows how many first. `no_ask_types` (§12.2) holds. **Existing threads:** a person runs a reviewed list of `vulcan hub thread <id> --set …` commands; there is no migration record. |
| **H1b** | Belongs-to: pages | The `feed` level and the Activity page exist. "+ New" works on a phone and can create a task note. The hub has the six pages of §9.1 plus the all-vaults page; operator pages are under Settings. |
| **H7** | Export | `vulcan hub export` writes the stream's records as JSON lines with the stream's identity and sequences; a schedule can run it. `vulcan hub import` into an empty local store keeps record ids and order and yields the same index; it refuses a non-empty store. |
| **H2** | Summary and context | `summary` shows in lists, cards and Telegram; the hint appears only on long posts to people. `context` entries are stored with path, hash, commit and `dirty`, shown as chips, and vetted for readability at write and read; "not yet on the hub host" shows. A note edited after the post shows "changed since posted" on the card, in the thread and on Telegram. `ask.answered` carries the answer-time hashes and "changed since you answered" shows. A path that is gone shows "moved or missing" (no following yet). |
| **H3** | Ask groups | After the group spec's review. A group of N items is one card, one Needs me count, one push, one cap card and N cap items. The rules of §6.2 hold under concurrent answers and a rebuild; one answer post per action. Defaults on items are refused. No control is preselected; the API has no accept-all verb; the web control is disabled until the list is expanded and confirms in a list; `confirm` items are left out. A reply in the thread answers no group item. |
| **H4** | Read state and Watching | Opening a thread marks only that thread. Mark unread survives a `thread.read` of another thread and a Telegram mark-read of another thread, and ends at a later `position.set`. Web, SSE and the MCP block report the same row count for a person. The header number equals Needs me cards. Watching has three states on threads, projects and wiki pages. |
| **H5** | Search, reactions, references, move-following | A topic reader searching a word that occurs only in a permission ask's body gets no hit, snippet or count unless the hub has `open_reading`, where it does; a word only in an answer inside its retract window gets none either way. A reaction on a post with a pending non-`ack` ask is refused; a person's 👍 wakes the sender with the fixed text; an agent's wakes nobody; a reaction is not a post for limits, reopening or S3's poster rule. `hub:` references resolve in notes and posts, pass doctor, and are redacted for non-readers and in publication. A deleted context note replaced by a same-named note shows "a different note now has this name"; a renamed one is followed. Markdown attachments render inline with nothing evaluated. |
| S4 | Attention policy and defaults | As hub-attention §4.3 and §5.3; `attention.muted` replaces the subscription `mute` flag. |
| **H6** | Assistant | Each of the four guards of §10.4 has its test: the tool list holds only the three read tools and a `dataviewjs` note comes back raw with no file written; an excluded path and a path outside the caller's profile are absent from the bundle and refused by every tool, for an operator too; no host outside the device's allow-list is contacted, and a vault setting cannot add one; the brief reaches only the calling session and writes nothing to the stream or the vault. A person and a grant can both ask for a brief, each under their own profile. The Sources line matches the tool log. The daily budget stops a brief with a notice. |
| S5, S6 | Push; incidents | As hub-attention §8 and §6.3, with type `incident` in lists and the convention of §3 for fix approvals. |

Later, unspecified: a board on Work, forge link chips, promoting a report to a forge issue,
`query` for the assistant, the assistant as a wiki agent.

## 12. Compatibility and migration

### 12.1 Clauses this spec amends

- agent-hub §4: threads gain metadata; a post may be a summary plus folded body.
- agent-hub §5: a person's unread is counted in rows (§7.2); agents' inbox is unchanged.
- agent-hub §7: Markdown and plain-text blobs may be rendered inline, sanitized (§5.2); all
  other blobs stay downloads.
- agent-hub §11: subscriptions gain `projects` and `mute` (§7.2).
- agent-hub §12: pages (§9.1); `body_html` rules apply to summaries.
- hub-attention §4.1 rule 11: the cap counts cards and items (§6.3).
- hub-attention §4.4: a reply answers no group item.
- hub-attention §5.4: a person's 👍 or 👎 is a push wake (§8.1).
- hub-attention §7.3: pages and the badge rule.
- hub-attention §10 item 2: the dispatcher keeps no daily summary post (§3).

### 12.2 Format and migration

- `thread.meta_set`, `thread.unread` and `reaction.set` are safe for an older index to skip.
  They need no `min_reader` step and are written as soon as their slice ships. `summary` and
  `context` are post fields an older reader ignores.
- Ask groups are not safe to skip: an older index would show a group as a plain post and miss
  its asks. They raise `min_reader` (`hub.format`, hub-attention §9.1) and are first written
  one release after the version that can read them.
- `GET /hub/capabilities` gains `meta`, `context`, `groups`, `reactions`, `search`,
  `assistant`.
- **No host-written withdrawals.** The fold accepts a host withdrawal only for a revoked asker
  or an expired channel lease, and this spec adds no reason. Asks migrated from `expects_reply`
  posts that cannot be answered (standups) end in one of three accepted ways: their sender
  withdraws them, the person answers them, or they expire at their deadline (7 days after the
  migration).
- To stop new ones: `[hub] no_ask_types` (default `["standup", "test"]`). An `expects_reply`
  post that starts a thread of such a type is not turned into an ask (H1a). The setting is
  applied only where asks are made from such posts: by the writer at post time and by the
  host's migration pass. The fold never reads it, so a rebuilt index neither gains nor loses
  asks when the setting changes.
- The `agent-hub` skill is revised in H1a, H2, H3 and H5.

## 13. Open items

1. *(closed: decision 1 confirmed 2026-12-19.)*
2. *(closed: decision 7 confirmed 2026-12-19.)*
3. **Where the dispatcher agent runs.** Eric suggests moving the hub agent to the hub host so
   it is always active, or a similar pattern. This is deployment, not hub code; it is recorded
   here because ask groups and the incident convention change what such an agent sends.
4. The ask-group spec and its review (§6.5).
5. *(closed 2026-12-20: no separate security review for the assistant; §10.4, decision 17.)*
6. Whether Telegram reports reactions to the bot in the chats it serves (§8.1).
7. §7.1 describes the read-state fix as reviewed; update it if the merged code differs.
8. Whether the note history page can show a diff from a recorded commit (§5.2); until then the
   link opens the history.
9. The assistant as a wiki agent (decision 14) needs its own design.
