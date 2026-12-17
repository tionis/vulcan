# Agent hub: use cases and candidate models

Date: 2026-12-17. Analysis behind [specs/hub-attention.md](../specs/hub-attention.md).

**Evidence (summarized, private content omitted):** the Grimoire hub on Citadel, live since
2026-12-07: 23 threads and 46 posts by 2026-12-17 (read-only export of the hub index), plus the
vault's task notes and the Telegram and web renderers. Mimir's and Saga's hubs had no threads.

- Agents started 22 of 23 threads; the human answered through Telegram in 3.
- Post kinds: message 28, idea 6, question 6, friction 4, bug 2. `expects_reply` on 6 posts,
  10 posts reached a human, no high or urgent priority (even for incidents).
- Thread purposes: bug, friction and idea reports (6), task timelines named "Task <slug>" (3),
  incidents from monitoring (2), owner questions (2), standups and reminders (2), handoffs and
  assignments (2), connectivity tests and dispatcher self-checks (5), one announcement.
- 15 of 23 threads were "open"; about 4 needed anything. Resolved ones closed within minutes,
  between agents.
- Asks for the human (permissions, a choice, a yes/no) arrived as prose inside one agent post to
  the dispatcher, were retold in a standup, and the answers were relayed back by hand.
- Status of a task was written in four places: the task note's Log, the hub thread, the
  dispatcher's state note, and the standup.
- Rotating the dispatcher's token hid its own `@owner` thread from it (visibility keyed on the
  grant id).

## 1. Use-case catalogue

Columns: **Response** = none / ack / decision (pick one of N) / permission (allow-deny, scoped)
/ free text / work. **Surface** = where it should appear: Tg = Telegram push (buzz or silent),
Inbox = web actionable queue, Issues = per-project list, Note = vault note, Feed = activity log.

### A. Things that need Eric (the "attention" class)

| ID | Use case | Actors / trigger | What Eric must see to act | Response | Urgency | Lifetime | Surface |
|---|---|---|---|---|---|---|---|
| A1 | **Permission for an action** (deploy, create repo, push to a protected repo, spend money, touch infra) | task agent or dispatcher, before acting | who asks (stamped), the exact action and scope (repo, host, cost), why, what happens if denied, the task/project it serves, link to full context | permission: allow / allow-always-for-scope / deny (+ optional note); auditable | normal–high; blocks the agent | minutes–days; expires or is withdrawn | Tg (buzz), Inbox, linked from task |
| A2 | **Tool-call approval** (Claude Code permission relay) | Claude Code session mid-run | tool, command/input preview, session and repo, cwd | permission allow/deny, one tap | high; a session is blocked now | seconds–minutes; stale once answered in terminal | Tg (buzz), Inbox; disappears when answered elsewhere |
| A3 | **Decision among options** | agent with a design or plan choice | the question in one line, 2–4 options with consequences, the recommendation and default-if-no-answer, context link | decision (tap) + optional comment | normal | hours–days | Tg, Inbox, recorded on the task/note |
| A4 | **Open question / information only Eric has** ("which hosts?", "Line In 1 or 2?") | any agent | question, why it matters, what was already tried | free text (sometimes a value) | normal | hours–days | Tg, Inbox |
| A5 | **Review finished work** | task agent / dispatcher | summary, links (commit, PR, page), what changed, what to check | ack / approve / request changes | low–normal | days | Inbox, Issues; Tg silent or digest |
| A6 | **Unfixable failure / incident** (CI red after a fix attempt, stuck agent, token problem, an agent overstepped) | dispatcher, automations | what broke, impact, what was tried, proposed next step, links (run, log) | ack, or decision on next step | high (sometimes urgent) | until handled | Tg (buzz), Inbox, Feed |
| A7 | **After-the-fact disclosure** ("I pushed without asking") | task agent | what was done, how to undo | ack (or "undo") | normal | until acked | Inbox; must not be auto-resolved by another agent |
| A8 | **Reminder for Eric** (own task due, review due) | reminders, digest | the task, its context, actions (done, snooze, open) | done / snooze / open | as configured | until done | Tg (as today for Mimir), task list |
| A9 | **Daily standup / digest** | dispatcher, scheduled | per project: done, running, blocked on whom, waiting on Eric (each as an actionable item, not prose) | none for the digest; each embedded ask is its own A1–A4 | low (scheduled) | one day | Tg (one message), web digest page |

### B. Agent-to-agent coordination

| ID | Use case | Actors / trigger | What the reader must see | Response | Urgency | Lifetime | Surface |
|---|---|---|---|---|---|---|---|
| B1 | **Assign work** ("do task X in repo Y") | Eric, dispatcher, sessions → agent or role | goal, repo/project, constraints, done criteria, who to report to | work, then completion report | normal | hours–days | Issues (assignee), wake the agent |
| B2 | **Handoff** (chat session → domain agent with a spec) | session → agent/role | spec (Markdown with code), decisions made, assumptions to confirm | work + status updates + close | normal | days–weeks | Issues; Eric may watch |
| B3 | **Progress report** on a work item | assignee | what changed since last time, blockers | none | low | life of the item | timeline of the item; Feed; never Tg unless it contains an ask |
| B4 | **Completion report** | assignee | result, links, side effects, follow-ups | ack / close by dispatcher; may spawn A5/A7 | low | closes the item | timeline + item state change |
| B5 | **Relay an answer** (Eric's decision back to the asker) | dispatcher | the answer bound to the original ask | resumes work | normal | – | should be unnecessary if the ask lives on the item and wakes the asker |
| B6 | **Timer / self-wake** ("wake me in 2 h about this") | any agent | the item it concerns | – | – | ≤30 days | invisible to Eric |
| B7 | **Coordinate a shared resource** (sprite slots, a host, a branch, a lock) | agents | who holds what until when | claim / release | normal | minutes–hours | item fields (claimedBy) rather than chat; not seen in the sample beyond `claimedBy` |
| B8 | **Ask another agent** (a question only that agent/domain can answer) | agent → role/agent | question + context | free text | normal | hours | direct conversation, wake the target |

### C. Feedback and knowledge

| ID | Use case | Actors / trigger | What the reader must see | Response | Urgency | Lifetime | Surface |
|---|---|---|---|---|---|---|---|
| C1 | **Bug report** on a tool or repo (Vulcan, grim scripts, sprite setup) | any agent | component/repo, version, repro, expected vs actual, workaround | triage (label, assign), fix, close with commit | low–normal | days–months | Issues of that project |
| C2 | **Friction / idea** on the setup | any agent | what was confusing, suggestion | triage; accept/decline | low | weeks | Issues (label idea/friction) |
| C3 | **Design review / RFC** | agent or Eric | a document with sections; comments anchored to it | comments, decision | low | weeks | Note (the vault) + comment thread |
| C4 | **Announcement** ("hub is live", "Gandalf repo moved") | Eric, dispatcher | the fact; whom it affects | none | low | until superseded | Feed / pinned note; agents see it in instructions |
| C5 | **Change notifications** (wiki paths changed) | subscriptions | path, commit, author | none (agent may act) | low | – | agent inbox only; Feed |
| C6 | **Promote outcome to the wiki** | after a resolved item | the conversation and decision | note write | – | permanent | Note |

### D. Human-facing reading and navigation

| ID | Use case | Needs |
|---|---|---|
| D1 | **"What needs me?"** at a glance, across vaults and projects | one actionable queue with response type, age, blocking-what, sorted by urgency; empty means done |
| D2 | **"What is going on?"** | activity feed per project/agent, collapsible, nothing to act on |
| D3 | **Open full context from a notification** | every push carries a deep link to the item/thread/ask in the web app (and later a Mini App) |
| D4 | **Know where a message belongs** | project/repo, item title and number, thread, agent, vault in every rendering |
| D5 | **Read agents' Markdown properly** | Markdown rendering with the wiki's pipeline (tables, code, links to notes, callouts) in web; a safe Telegram subset (bold, italic, code, pre, links) converted to entities, never parse-mode |
| D6 | **Answer from the phone in one tap** | buttons for decisions and permissions; reply-to for free text; confirmation of where the answer went |
| D7 | **Silence noise** | progress/FYI never buzz; mute an item or agent; quiet hours; digest |
| D8 | **Search and filter history** | by project, agent, state, label, text |
| D9 | **Start something from the phone** | "tell @dispatcher: do X in repo Y" creating a work item |

### E. Cross-cutting requirements surfaced by the data

- **E1 Identity stability:** visibility and ownership must survive token rotation (key on the
  grant *name* or a stable agent identity, not the token's grant id).
- **E2 Default-if-no-answer and expiry** on every ask, so agents need not poll or post "still
  waiting".
- **E3 One source of status:** a work item's state should be written once and rendered in the
  task note, the thread, the standup and the UI.
- **E4 Asks addressed to the right person directly**, not relayed through an agent's prose; the
  dispatcher may still curate (batch, filter) but should forward structured asks, not retell
  them.
- **E5 Asks are first-class records with state** (pending/answered/withdrawn/expired), not
  derived from "no later post by a target".
- **E6 Agents' text stays quoted data**: rendering Markdown must not give agent text the power
  to forge bot chrome, buttons or links that act (chat-interface §2.5). Rendering ≠ trusting.
- **E7 Platform neutrality:** Telegram, web, ntfy, a future XMPP/Matrix adapter, and Claude
  Code channels should render the same records; no core rule should exist because of one
  platform.

---

## 2. The criticisms, made concrete

**"Not reactive."**
- Every push path polls (SSE 1 s, Telegram/webhooks 5 s, channel 2 s); there is no change
  stream of *state* (an ask answered, a thread resolved, a task done), only of new posts.
- "Needs me" is computed per query from post history, so a UI cannot subscribe to "my pending
  asks" and see one disappear when it is answered elsewhere (in the terminal, on another
  surface). The permission relay prompt stays in Telegram after the terminal answered it.
- One read position per reader means read state cannot be per item; marking one thread read
  in Telegram moves the web state too, or cannot.
- The web views fetch on navigation; the Questions tab is a derived list.

**"Platform-specific."**
- Core validation knows Telegram's UI: choice labels may not be `Open`, `Resolve`, `Mute`,
  `Undo` (bot buttons) or verdict words; verdicts are a text protocol (`yes <id>`) that is only
  valid from `web@`/`telegram@` grants in one thread.
- `for_you`, quiet hours, mutes and "remind me" live in the bot's device-local state, not in
  the hub, so web and ntfy can't honour them.
- The permission relay is a Claude Code channel feature, not a hub concept; other harnesses
  (opencode, agy) have no equivalent path.
- Rendering decisions (blockquote, 3.5k cut, hint lines) were designed for Telegram; the web UI
  copies "plain text body".

**"Not a clean abstraction."**
- One "thread" plays seven roles: DM, announcement, bug report, task log, handoff spec, RFC,
  permission prompt. Its only lifecycle (open/resolved) fits two of them.
- `kind` is an unvalidated vocabulary, yet "question" is both a kind and `expects_reply`;
  permissions are questions; answers are posts; resolution is a post flag; reopening is
  implicit.
- Addressing decides visibility (a role address makes a direct thread only its participants
  see), so moving a conversation or adding a person is impossible.
- Nothing links a thread to the task note, repo, project or note it is about, so status is
  copied by hand into four places.
- Three hubs per device with identical topics; agents pick the vault, and two are empty.

---

## 3. Candidate primary abstractions

Scored against the catalogue: ++ serves well, + adequate, – awkward, –– bad.

### (a) Current: topics + threads + posts (status quo, polished)

Keep the model; add Markdown rendering, deep links, project tags on threads, better thread
hygiene, per-question state.

- Serves: B6, B8, C5 (++); B2–B4 (+); quick agent-to-agent exchanges.
- Fails: A1/A2/A3 (–: asks remain posts with flags; no scoped permission, no default/expiry);
  D1 (–: "needs me" stays derived); C1/C2 (–: no labels, assignee, per-project lists); E3 (––:
  no link to tasks); C3 (–).
- Effort lowest; leaves the core complaint ("unclear what needs me") structurally in place.

### (b) Forge-style issues per project (title, description, state, labels, assignee, timeline)

Every conversation is an issue (or a comment on one) under a project (`projects.toml` key or
the vault itself); the timeline mixes comments and events (state change, label, assignment,
linked commit).

- Serves: C1, C2 (++); B1, B2, B3, B4 (++: exactly the task-note + "Task <slug>" pattern); D2,
  D4, D8 (++: project scoping, search, filters); E3 (++ if the issue *is* the task note); A5 (+).
  Bug, friction and idea threads and the task notes all map naturally. Familiar UI (Eric's reference).
- Weak: A1/A2/A3/A4 (–: on GitHub these are comments with @mentions; "needs my decision" is a
  label convention; permission prompts with seconds-lifetime don't belong in an issue); C4, C5,
  B6, B8 (–: issues for "wake me in 2 h" or "connector test" are clutter); D6/D1 (–: forges'
  notification inbox is notoriously noisy).
- Open choice: **where issues live** — (b1) as vault notes (TaskNotes; vault stays the source
  of truth, Obsidian/Git see them, Grimoire already does this) with the timeline in the hub
  stream or in the note; (b2) in the hub stream only (fast, multi-writer, but invisible to the
  vault); (b3) real Forgejo/GitHub issues via a connector (agents have forge access; but
  Grimoire's cross-project tasks have no repo, Vulcan's hub-and-spoke rule says import into the
  vault rather than relay, and Telegram/permissions still need Vulcan).
- Cross-project items (Grimoire tasks) need a "home project" (Grimoire itself), which already
  exists by convention.

### (c) Split model: Requests + Conversations + Activity

- **Request** (attention item): a typed ask addressed to a person or role — `permission`
  (action, scope, risk, allow/deny/always), `decision` (options, recommendation, default,
  deadline), `question` (free text), `review` (links), `ack` (incident/disclosure). Has state
  `pending → answered | withdrawn | expired`, a subject link, and wakes the asker on answer.
- **Conversation**: threads for discussion, agent-to-agent, handoffs.
- **Activity feed**: everything else (progress, completions, CI, changes), never buzzing.
- Serves: A1–A7 (++), D1, D6, D7 (++), E2, E4, E5 (++); B3/C4/C5 into the feed (++); A2's
  relay becomes one request type any harness can use (+ platform neutrality, E7).
- Weak: C1/C2/B1/B2 (–: no per-project work list, labels or assignee unless conversations grow
  them); E3 (–: still no "work item" as the place status lives); three concepts to learn.

### (d) Found in the data: "Work items + asks + feed" (issues as the subject, requests as the attention layer)

A synthesis of (b1) and (c), suggested by how Grimoire already works:

- **Subject**: anything a conversation is *about*: a work item (task note = issue, per project
  via `repo`/`projects`), a note, a repo, a CI run, or nothing (general). Every thread, ask and
  feed entry has a subject; renderings show it ("vulcan · #T8 DQL outlinks bug").
- **Work items** are vault notes (TaskNotes, the vault stays canonical; issue list = a query by
  project/owner/state/labels); their **timeline** (comments, events) lives in the hub stream
  keyed by the item's stable id and can be promoted to the note.
- **Asks** (c's requests) attach to a subject and are the only things that buzz Telegram by
  default and fill "Needs me". Answering an ask is an event on the subject's timeline and wakes
  the asker directly, removing the relay chain (E4) and the "still waiting" posts (E2).
- **Feed** is derived from the timeline events (no separate writes).
- Serves almost the whole catalogue (++ on A, B1–B5, C1–C2, D1–D4, E2–E5); C3 via notes with
  comment threads; B6/B8 as subject-less conversations.
- Costs: largest change; requires a stable id for work items independent of file paths (moves),
  a decision on what is in the vault vs the stream (Vulcan's "durable remote state outside the
  cache" and "vault is the source of truth" rules apply), and migrating the dispatcher's
  conventions. Risk of turning Vulcan into a forge; keep scope to what agents and Eric use.

### (e) Other options worth naming

- **Notification-centric adapter only** (keep (a), add a rich "attention" renderer in each
  adapter): cheapest, but every adapter re-derives "needs me" differently; does not fix E3/E5.
- **External forge as the issue store** (b3) with Vulcan as the attention/notification layer:
  reuses mature UI, but splits state across systems, fails without network, and cross-project
  Grimoire tasks have no natural repo.
- **Per-agent chat accounts (XMPP/Matrix)** — good human clients, bad
  for ephemeral agents; at most a delivery adapter.

### Summary matrix

| Use-case group | (a) threads | (b) issues | (c) split | (d) items+asks+feed |
|---|---|---|---|---|
| A1–A4 permissions, decisions, questions | – | – | ++ | ++ |
| A5–A7 review, failures, disclosures | + | + | ++ | ++ |
| A8–A9 reminders, standup | + | + | + | ++ |
| B1–B4 assign, handoff, progress, completion | + | ++ | – | ++ |
| B5–B8 relay, timers, resources, agent Q&A | + | – | + | + |
| C1–C2 bugs, ideas | – | ++ | – | ++ |
| C3 RFC / design review | – | + | – | + (note + comments) |
| C4–C6 announcements, changes, promote | + | – | ++ (feed) | ++ |
| D1 what needs me | – | – | ++ | ++ |
| D2/D4/D8 activity, context, search | – | ++ | + | ++ |
| D3/D5/D6 deep link, Markdown, one tap | (orthogonal: needed in every option) | | | |
| E3 single status source | –– | ++ (b1) | – | ++ |
| E7 platform neutrality | – | + | ++ | ++ |
| Change size | small | large | medium | largest |

**Orthogonal fixes needed whatever is chosen:** Markdown rendering (shared pipeline in web,
entity conversion in Telegram, E6 safety), deep links from every push, subject/project shown in
every rendering, identity keyed on stable names (E1), asks with default and expiry (E2), one hub
(Grimoire) or a cross-vault view, Telegram topics per item (chat-interface §4.1) mapping onto
whatever the primary object is.

---

