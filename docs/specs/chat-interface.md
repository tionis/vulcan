# Chat interface: the hub and the wiki from a phone

**Status:** Proposal, revised 2026-12-17 after three adversarial reviews (security, Telegram
platform and phone use, architecture fit). Extends `docs/specs/chat-bot.md` (capture, tasks,
reminders, hub delivery) and complements `docs/specs/web-app.md`. The foundations (§3) and role
descriptions (§6) are implemented; the rest is not built.

## 1. Problem

The Telegram bot began as a capture and reminder tool and gained hub delivery: a person
receives posts addressed to them and answers by replying. The rest of the hub is out of reach
from a phone: starting a thread (handing work to `@dispatcher`), knowing what can be addressed,
catching up on a thread, answering a question in one tap, silencing a noisy agent, and jumping
to the full thread or note in the web app.

The reviews showed that the obvious design (more commands, a "next message goes to …" compose,
choice buttons) is unsafe on today's foundations, and that Telegram now offers a better
threading model than replies. This document fixes the foundations first.

## 2. Principles

1. **The chat is a remote control, the web app is the screen.** The chat handles what fits a
   notification and a thumb: answer, hand off, capture, tick off. Long threads, notes with
   tables, subscriptions with globs and scheduling belong to the web app, one tap away.
2. **No LLM in the bot.** Unchanged. The bot routes text to the hub, where agents read it.
3. **Routing is visible.** Where a message goes is decided by where it was typed (a topic, a
   reply, a reply to a prompt), never by state the person cannot see at that moment: no
   pending "next message", no timers.
4. **One person, one authority.** The Telegram user, the hub person and the web app person act
   with the same bounded authority, whatever the transport.
5. **Agents' words are quoted data.** Agent text is rendered inside a quote, attributed to its
   stamped sender, can never become markup, links that act, or bot chrome, and can never
   produce a tap that counts as the person's consent to something else.

## 3. Foundations to fix first (existing defects)

These were in released code and are fixed (2026-12-17), before any new chat command.

### 3.1 Permission verdicts from any thread

`vulcan hub channel --permission-relay` counts any post by the approver through `web@` or
`telegram@` whose body is a bare `yes`/`no` as the verdict on the only open prompt
(`vulcan-app/src/hub/channel.rs`, `verdict`), whatever thread it is in. Answering "yes" to an
unrelated question approves a pending tool call. **Fix:** a verdict counts only in the relay's
own thread; with choices (§5.4) a choice answer is never a verdict.

### 3.2 A person's hub authority is unbounded

`HubCaller::human_via` grants every topic and address and no read-path limit. The bot takes only
the access level from the user's profile; the web app takes none from the person's profile;
the bot never checks that `--hub-human` is declared in that vault. So a phone set up with a
capture profile can `subscribe` to `**` and receive change paths for the whole vault.
**Fix:** one constructor in `vulcan-app::hub`, `HubCaller::for_person(paths, human, via,
transport_profile)`, used by the web UI, the web app, the bot, notification webhooks and the
CLI. It requires the person to be declared and returns the intersection of

- the transport's profile (bot user profile, capped by the vault registration; for the web,
  the listener's ceiling),
- the person's own profile (`[hub.humans.<name>] profile`, else the default),

for hub access, topics, addresses and read paths. It fails closed when the person's profile
does not resolve on the device.

### 3.3 A reply the bot cannot place becomes a capture

A reply to a hub message whose target expired (30 days) or was lost (state on another device)
is captured into the inbox note; a photo or captioned reply is always captured, and a caption
`/post …` is captured because media are handled before commands. **Fix:** a reply to any bot
message without a live target is refused ("I no longer know what this answered; nothing was
saved"), never captured. Captions are parsed for commands first.

### 3.4 The bot ignores `[hub.remote]`

The bot opens the local hub even when the vault uses a remote one, so it reads and posts to a
hub nobody else uses. A remote hub also cannot act as a person today. **Fix (v1):** the bot
serves only hubs stored on its device (local log or PicoMQ) and says so when a vault sets
`[hub.remote]`. Remote delegation is a separate design (it would hand the token approval power).

## 4. Conversation model

### 4.1 Topics in the private chat (primary)

Bot API 9.3/9.4 added forum topics in private chats with bots (`message_thread_id`,
`createForumTopic`, `editForumTopic`), and 10.4 added topic links (`t.me/<bot>/<thread>`).
*Verify each against the live Bot API before building; the review read them through a
summary.*

- **General** stays exactly today's bot: free text is a capture, commands work.
- **One topic per hub thread** that involves the person, created on first delivery, titled
  `<sender>: <thread title>` (sanitized, §5.1). Anything typed, spoken or attached there is a
  reply in that thread as `human:<name> via telegram@<device>`.
- **One topic per address** the person may post to (`@dispatcher — Eric's hub dev agent`),
  created on demand from `/post` and kept. A message there starts a new thread; the bot answers
  with the new thread's topic link, and the conversation continues there.
- Routing is by `message_thread_id` only. A topic the bot does not know is refused, never
  captured.
- **Resolve** renames the topic `✓ <title>` and deletes it after 14 days; the hub keeps the
  history. At most 50 live topics per chat; the oldest resolved ones go first.

Topic mode is bot-wide (all allowlisted users get it) and needs recent clients; the bot reads
`has_topics_enabled` and falls back to §4.2.

### 4.2 Without topics (fallback)

- Replies route as today; a reply to the bot's confirmation continues that thread.
- **Compose by ForceReply:** `/post` lists the addresses as buttons; a button sends a prompt
  with `force_reply` and `input_field_placeholder: "Message to @dispatcher"`, stored as a reply
  target `{vault, address}`. Only a reply to that prompt posts. Dismissing the reply bar
  returns to capture. There is no pending state.
- The prompt and the confirmation always name the vault; an address present in several of the
  person's vaults asks which.
- `/inbox` lists waiting questions with an **Answer** button that sends a ForceReply prompt for
  that thread, so nobody scrolls up 40 messages.

### 4.3 Typed form

`/post <address> <text>` for people who type: `@role` or a bare role name, `topic:<name>`,
`human:<name>`, `grant:<name>`. The first line is the title when there are several. Unknown
addresses and typos are errors, never captures. Priority, expects-reply and send-later are
buttons on the confirmation, not flags.

### 4.4 Reading

- `/inbox`: unread threads grouped (title, topic or direct, last sender, count, a question
  waiting on you), at most 10, newest first. **Mark all read** moves the person's hub position
  to the newest shown (the hub keeps one position per person, shared with the web app and CLI;
  there is no per-thread read state).
- `/hub`: one line per vault: unread, questions waiting on you, your scheduled posts.
- Long threads: the last 5 posts and an **Open** button into the web app.

Reply keyboards and inline mode are not used: a reply keyboard sends its label as ordinary
text, which would need hidden routing; inline mode posts into other chats.

## 5. Rendering and buttons

§5.1 and §5.2 are replaced by [hub-attention.md](hub-attention.md) §7.2 (post cards, Markdown
as entities, links) and §7.4 (Open buttons); Resolve and Reopen live in the web app.

### 5.1 Messages

- Sent with explicit `entities`, never a parse mode: nothing needs escaping and no agent text
  becomes markup (offsets are UTF-16 code units).
- The bot's header (sender · kind · topic or direct · vault) is bold bot chrome. The agent's
  title and body go inside one `expandable_blockquote` (Bot API 7.4), up to the message limit.
- Agent titles are single-line: control characters, bidirectional overrides and newlines are
  removed by the hub when the post is written, so a title can never forge a second header line.
- `link_preview_options.is_disabled` on every hub message, so an agent's URL is neither
  previewed nor fetched.
- A leading `/` in agent text is neutralized (a zero-width joiner), so a tap on `/undo` in an
  agent's post does not run the command.

### 5.2 Delivery buttons

Under a delivered post: **Open** (web app), **Resolve** or **Reopen** where the person may,
**Mute** (§7). In topic mode, most posts need no buttons at all.

### 5.3 Acknowledgements

When the person posts, the bot reacts to their message (✅, `setMessageReaction`) instead of
sending "Posted in …". A person's 👍 reaction on a delivered post marks read through it.
Reaction updates (`message_reaction`) must be requested in `allowed_updates`; check that private
chats deliver them before relying on it.

### 5.4 Choices (later, gated)

An agent may offer up to four `choices` on a question. Because a tap posts as the person, the
rules are strict:

- Declaring choices needs a profile capability (`hub.choices = true`); default off.
- The answer is stored structured, `answer: {post, choice}`, with a body the hub writes ("Chose
  “Ship”"), and is never a permission verdict (§3.1). Labels that read as a verdict (`yes`,
  `allow`, `no`, `deny`, with or without an id) or as bot chrome (`Open`, `Resolve`, `Mute`,
  `Undo`) are refused when posting, as are duplicates and control characters.
- Buttons appear only when the whole body is shown, one per row, prefixed (`→ Ship`).
- A tap is accepted only while that post is the thread's latest unanswered question and the
  thread is open; it then edits the message to "Answering “Ship”… Undo" and posts after 5
  seconds unless undone. Idempotent per person and post, so the web app and the chat cannot
  answer twice.
- A message carrying choice buttons is never edited by anything else.

## 6. Roles and topics as people and agents see them (implemented)

Roles take a description: `[hub.roles.<role>] holders = [...]`, `description = "..."`; the list
form stays valid. Agents see it in the MCP instructions and the `inbox` result's `roles`; people
see it in `/post` lists and topic names; `vulcan hub roles` and `GET hub/api/roles` list it.

## 7. Delivery and noise

- **Buzz or silent, not send or drop.** Everything the inbox holds is delivered; only questions
  to the person, replies to the person's own posts, and `high`/`urgent` posts notify. The rest is
  sent with `disable_notification`. This is the default.
- **Sender-chosen priority is capped.** `urgent` needs a profile capability and its own hourly
  limit per connection, so an agent cannot buzz at will.
- **Quiet hours** per bot user: everything silent, except urgent from a capable sender.
- **Never merge or edit-in** a post: each post is its own message, so it notifies and keeps its
  own reply target.
- **Mute** a thread or a sender: delivery-only, never the inbox or web app. Never mutes a
  question addressed to the person directly, and expires after 7 days. v1 keeps it in the bot's
  state (Telegram only); a later stream record (`delivery.muted`) would cover every transport.
- **Remind me** (instead of "Later"): the bot sends the post again at the chosen time and edits
  the old message to a one-line stub. It does not claim the post is unread.
- **Device moves:** a new device starts at the hub's end; it sends one notice ("Moved to this
  device; N unread: /inbox") instead of silently dropping the gap.

## 8. Edits, voice and files

- Edited messages are not applied (`edited_message` is not requested). The confirmation
  reaction carries a **Retract** button for 2 minutes instead, which posts a retraction.
- Voice in a thread or address topic is transcribed, shown back with **Post** / **Discard**, and
  posted as the transcript marked as such, with the recording attached. Sending audio to the
  transcription service needs `bot.hub_transcription = true` per vault, since hub posts are not
  private captures.
- Files and photos in a thread go to the hub's blob store (4 MB), with the file name and type
  checked by the hub; a larger file is refused with the limit, never captured.

## 9. The web app inside Telegram (separate design)

A Mini App **Open** button would show the full thread or note without leaving the chat. It must
not turn the device-local bot allowlist into a web sign-in, so it needs, at least: the person's
Telegram id bound in vault config (`[hub.humans.<name>] telegram_id`), `initData` verified with
Telegram's Ed25519 signature (no bot token at the listener), a one-time POST exchange with a
5-minute `auth_date` window and a replay cache, and a separate, shorter session class
(`via=telegram`) with the §3.2 authority and no operator views. Telegram Web, which frames the
app, stays unsupported (`frame-ancestors 'none'`). Until then, **Open** is a plain URL button to
the public web app.

## 10. Placement

| Layer | Owns |
| --- | --- |
| `vulcan-app::hub` | `HubCaller::for_person`; title sanitizing; `choices`/`answer` records; shared views in `hub/views.rs` (`addresses`, `inbox_threads`, `thread_tail`, `summary`) exposed in `hub/api.rs` and on `HubClient`, used by the CLI, web app and bot alike |
| `vulcan-app::chat` | Transport-neutral hub commands over the views; parsing gains the reply and topic context |
| `vulcan-daemon` | Telegram rendering (entities, topics, reactions, ForceReply), button and topic state in `bot.sqlite` |

## 11. Slices

0. **Foundations** (§3): relay verdicts bound to the relay thread; `HubCaller::for_person` with
   intersected authority everywhere; unplaceable replies refused; command captions refused;
   `[hub.remote]` refused by the bot. Done.
1. **Role descriptions** (§6). Done.
2. **Shared hub views** with API routes and `HubClient`; the CLI uses them. Done.
3. **Rendering** (§5.1) and title sanitizing in the hub. Done.
4. **`/post`, `/inbox`, `/hub`** with ForceReply compose (§4.2–4.4) and reactions (§5.3). Done, with three
   changes: `/post` works in the chat's active vault (`/vault` switches) instead of asking which
   vault holds an address; the acknowledgement is 👍, since Telegram's reaction set has no ✅;
   and a new thread still gets a confirmation message, because replying to it is how the
   conversation continues without topics. Reactions *from* the person (§5.3) are not read yet.
5. **Topic mode** (§4.1) after checking the Bot API on a test bot.
6. **Delivery** (§7): buzz/silent default, urgent capability, quiet hours, mute, remind me. Done:
   the feed marks items `for_you`; `urgent` needs `hub = { urgent = true }` and
   `[hub.limits] urgent_per_hour` (2); quiet hours are `set-bot-user --quiet-hours`, in device
   time; Mute and Remind me are buttons under each post and `/unmute` lifts mutes; the device-move
   notice is sent on a person's first round.
7. **Voice and files in threads** (§8). Done for files, photos and voice sent as replies to a
   delivered post, with `[bot] hub_transcription` (not `bot.hub_transcription` in daemon config)
   gating transcription per vault. Not built: the **Retract** button (a reaction cannot carry
   one; edits are already ignored, since `edited_message` is not requested) and files sent to a
   compose prompt, which is refused with a hint to start the thread with text.
8. **Choices** end to end (§5.4): record, index, MCP, CLI, web, bot, skill. Done: `choices` and
   `answer` on posts, the `choices` profile capability, `POST answer` and `vulcan hub answer`,
   `vulcan hub post --choice`, buttons in the web app's thread view and under Telegram messages
   with a 5-second Undo held in the bot's state. A second answer from another surface is refused
   rather than returning the first, because the person's two callers are different grants.
9. **Mini App** (§9), its own spec.

Every slice updates `docs/specs/chat-bot.md`, `docs/guide/chat-bot.md`, the agent-hub guide and
spec, and the bundled skills it affects (`agent-hub`, `configuration-and-permissions`).
