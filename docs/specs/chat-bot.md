# Chat bot: capture and reminder delivery

**Status:** Draft implementation contract, 2026-11-07 (Roadmap 10.11). Telegram is the first and
only adapter.

## Purpose

A small, deterministic chat bot that the daemon hosts, giving one person (or a few allowlisted
people) a phone-friendly way into their vaults:

- **capture**: text, links, photos, and files into the vault, through QuickAdd capture choices, the
  inbox, or the daily note;
- **tasks**: create tasks from natural language, list what is due, and complete them;
- **reminders**: receive due reminders with buttons (done, snooze) that write back into Markdown;
- **lookups**: search, and read a note.

It replaces the deferred "Reminder delivery channels" item. Each command is a thin adapter over an
existing finite `vulcan-app` workflow, so the bot adds no write semantics of its own.

## Non-goals

- **No LLM chat.** The embedded assistant (Phase 9.21) was built and then retired because external
  runtimes over MCP gave a better experience. The bot never forwards free text to a model;
  free text is a capture. Speech-to-text for voice messages is opt-in transcription, not chat.
- **No multi-platform identity framework.** The retired 9.21.12 transport contract (principals,
  chat spaces, identity bindings) is not revived. The bot command layer is transport-neutral so a
  Matrix or Signal adapter can reuse it later, but v1 models only "allowlisted user → permission
  profile and vaults".
- **No external relay.** No webhook endpoint, n8n, or message broker is required. The bot polls
  Telegram with `getUpdates`, so it works behind NAT and on a laptop.
- **No group chats in v1.** Only private chats with allowlisted users are served.

## Placement

| Layer | Owns |
| --- | --- |
| `vulcan-core` | Inline reminder syntax and vault `[bot]` / `[tasks.reminders]` config types |
| `vulcan-app` | The reminder occurrence planner (`tasks reminders`, TaskNotes and inline tasks). `vulcan-app::chat`: transport-neutral commands: parse a chat message into a `ChatCommand`, run it against a vault with a permission guard, return a structured `ChatReply` (text blocks, buttons, attachments wanted). Reminder dispatch, resolution, and action workflows |
| `vulcan-daemon` | The `telegram-bot` optional service: Bot API client, long-poll loop, rendering `ChatReply` into Telegram messages, the reminder timer, and device-local state |
| `vulcan-cli` | `vulcan daemon config set-telegram-bot|set-bot-user|…` setup, `vulcan daemon bot-status`; `vulcan tasks reminders` lists planned occurrences |

The command layer never sees Telegram types, and the Telegram client never touches the vault.

## Configuration

### Device (daemon registry, `~/.config/vulcan/`)

The bot token is a device secret and the bot is device infrastructure, like the webhook alert
sinks. Telegram permits only one `getUpdates` poller per token, so configuring the bot on a second
device fails visibly (HTTP 409 from Telegram), which the service reports as a conflict instead of
retrying silently.

```toml
[bot.telegram]
token_env = "VULCAN_TELEGRAM_BOT_TOKEN" # variable holding the token; never the token itself
# api_base = "https://api.telegram.org" # HTTPS, or loopback HTTP (a local Bot API server, tests)

[[bot.telegram.users]]
telegram_id = 123456789                 # numeric user id; usernames are mutable and not trusted
vaults = ["notes", "rpg"]               # registered vault names this user may reach
default_vault = "notes"
profile = "bot-capture"                 # permission profile, capped by each registration's ceiling
reminders = true                        # this user receives reminders for these vaults
alerts = true                           # and the daemon's sync alerts for these vaults
digest = "07:30"                        # and a daily digest at this time (each vault's timezone)

[bot.transcription]                     # optional: speech-to-text for voice messages
base_url = "https://api.openai.com/v1"  # OpenAI-compatible; HTTPS, or loopback HTTP
model = "whisper-1"
api_key_env = "OPENAI_API_KEY"          # omit for a local server without authentication
# language = "de"                       # ISO-639-1 hint; detected when unset
```

- The service `worker.telegram-bot` is enabled when `[bot.telegram]` exists and the token
  variable is set, from the daemon's environment or `~/.config/vulcan/daemon.env`. There is no
  token file: `daemon.env` already is the device's private secret file. With the section but no
  token, the service is listed as disabled with the variable's name as the reason.
- Bot users may name vaults that were later unregistered; the bot skips them at runtime, so
  `vulcan vault remove` is never blocked by the allowlist. Allowlist edits apply without a restart.
- Unknown users get no reply at all, so the bot does not confirm that it exists. Their attempts are
  counted in status with the user id.
- The effective authority for a command is the intersection of the user's profile and the vault
  registration's ceiling, as for schedules. The bot can never widen what the device allows.
- `alerts = true` adds a `telegram` sink to the alert delivery worker: failed, conflicted, and
  paused synchronization is sent to these users for the vaults they may use, retried through the
  durable alert ledger like webhook sinks. The sink exists while some user has `alerts`, so
  turning it on for the first user needs a daemon restart; recipients are re-read at delivery.
  Sending does not poll, so it works while another device holds the bot's `getUpdates`.
  The polling bot also validates these users' vaults with `mdbase validate` semantics every 15
  minutes, under each user's effective profile, and sends error-level problems missing from the
  last report (`chat::validation::chat_validation_check`). The reported set is device-local chat
  state per chat and vault, so each problem is sent once and a fixed problem that returns is
  sent again; counts per vault go into the status file as `invalid_notes`. Vaults without
  `mdbase.yaml` are skipped, and a vault whose index the daemon keeps fresh is validated again
  only when its scan generation, its configuration, the user's entry, or the local date changed.
- Replying to a bot message with a time acts on it: a reminder is snoozed to that time, a
  "Later…" question snoozes the reminder it asked about, and a `/task` reply reschedules that task
  (`scheduled` when it has only that, `due` otherwise). Times are durations (`in 2h`, `90m`), clock
  times (`15:00`, `3pm`; past today means tomorrow), or task dates (`tomorrow 9:00`, `friday`,
  `2026-11-20 08:30`); a day without a time snoozes to `default_time`. A reply that is not just a
  time changes nothing and gets a hint; a reply to any other message is captured as usual.
- `digest = "HH:MM"` sends, once per local day per vault, the open tasks due or scheduled up to
  today with Done buttons and the reminders still to come that day, at or after that time. A
  vault with nothing to report sends nothing. The day sent is kept in bot state, so a restart does
  not repeat it.
- `[bot.transcription]` sends each voice message (not audio files) to `<base_url>/audio/transcriptions`
  (multipart `file`, `model`, `response_format = json`, optional `language`; 120 s timeout, no
  redirects) with the key as a bearer token. The transcript, whitespace collapsed to one line and
  cut at 4000 characters, becomes the capture text beside the embed (after any caption), and the
  reply adds a `Transcript:` line. On failure the recording is still saved and the reply says
  `Not transcribed:` with a sanitized reason (no URL or key). Voice is sent to that service, so it
  is device configuration chosen by the device owner, outside vault permission profiles; it is
  re-read per message. `vulcan daemon config set-transcription|clear-transcription` edits it.
- `bot-capture` is a suggested profile, not a built-in: read access plus writes limited to the
  inbox, daily notes, the TaskNotes folder, and attachments. The default when `profile` is
  omitted is `readonly`, so a forgotten setting cannot grant write access.

### Vault (`.vulcan/config.toml`, synced)

```toml
[bot]
default_capture = "inbox"           # "inbox" | "daily"
task_target = "tasknotes"           # "tasknotes" | "inline": what /task creates
attachment_folder = "Attachments"   # where sent files are saved
link_titles = true                  # a lone link is captured as [Page title](url)
daily_heading = "## Notes"          # optional: daily captures go at the end of this section
daily_format = "{text}"             # {text} {date} {time} (HH:mm) {datetime}, reminder timezone

[tasks.reminders]                   # implemented (slice 1)
inline = true                       # parse ⏰ / (@…) / [remind:: …] on inline tasks
due_dates = "ignore"                # "ignore" | "notify": 📅 alone fires at default_time
default_time = "09:00"
timezone = "Europe/Berlin"          # IANA name; the device's local timezone when unset

[bot.reminders]                     # implemented (slices 4 and 5)
catch_up_window = "24h"             # older missed reminders are not sent
snooze_options = ["1h", "tomorrow"] # buttons, at most 3 besides "done"
privacy = "full"                    # "full" (title and note path) | "title_only"

[[bot.reminders.privacy_overrides]]
glob = "GM/**"
privacy = "title_only"
```

## Commands

| Input | Effect | Workflow |
| --- | --- | --- |
| free text | capture to `bot.default_capture` | inbox capture / QuickAdd capture / daily append |
| a message that is only an http(s) URL | captured as `[Page title](url)` (the `og:title`, else `<title>`) when `bot.link_titles` is on and the user's profile allows network access to the page and each redirect (at most 3); otherwise, or when the page has no title, captured as sent. Built without the `web` feature, links are captured as sent | as above |
| photo, document, voice, audio, video | save under `bot.attachment_folder` (sanitized name, never overwriting) and capture `![[path]]` with the caption as text, plus the transcript of a voice message when `[bot.transcription]` is configured; at most 20 MB, the Bot API's download limit | `vulcan-app::chat::run_chat_attachment` |
| `/c <text>`, `/capture <text>` | capture to the default target | as free text |
| `/daily <text>` | append to today's daily note | periodic append |
| `/qa`, `/qa <choice> <text>` | list the configured QuickAdd choices, or run the one whose name is the longest case-insensitive prefix of the message (ending at a word boundary), with the rest as `{{VALUE}}`. Capture choices render `capture_to`, create a missing note when `create_file_if_missing` is set (optionally from its template), and add `format` (default `{{VALUE}}`, `- [ ] ` prefixed for task choices) after `insert_after.heading`, prepended, or appended. Template choices create `folder.folders[0]/<file_name_format>` from `template_path` and refuse an existing note. Active-file, file-picker, folder-picker, and macro choices are refused. Undo applies when the run wrote one note | `vulcan-app::quickadd::run_quickadd_choice` |
| `/task <natural language>` | create a TaskNotes task (date, time, priority, and tags parsed as in `vulcan tasks add`), or an inline task in the inbox note with `bot.task_target = "inline"` | TaskNotes create / inline task create |
| `/today`, `/due [7]` | open inline and TaskNotes tasks due or scheduled up to today (or N days ahead), each with a Done button | Tasks query |
| `/reminders [24h]` | upcoming reminders | tasks reminders |
| `/find <query>` | top 8 search hits, each with a button that sends the note | search |
| `/note <path or title>` | send the note as text (split at 4096 characters) or as a file when it is long | note get |
| `/post [address] [text]` | for a user mapped to a hub person (`hub_human`), in the active vault: no address lists `addresses` as buttons, each sending a `ForceReply` prompt (`input_field_placeholder` "Message to <address>") stored as reply target `hub_compose`; an address alone sends that prompt; with text, posts at once. Addresses are `@role`, a bare role name, `role:`, `topic:`, `human:` or `grant:`, checked against `addresses`; anything else is an error. With several lines the first is the title. A new thread is confirmed by a message whose reply target is the new post, and the person's message gets a 👍 reaction | hub `addresses`, `post` |
| `/inbox` | the person's `inbox_threads` (at most 10) with **Answer** (a `ForceReply` prompt whose reply target is the question), **Read** (`thread_tail` of 5, reply target the newest post) and **Mark all read** (`inbox` with `mark_read_through` = `read_through`); with text, a capture as before | hub `inbox_threads`, `thread_tail`, `inbox` |
| `/hub` | one line per vault of the user with a readable hub: `summary` | hub `summary` |
| `/unmute` | the chat's hub mutes in force, each a button that lifts it | bot state |
| `/vault [name]` | show or switch this chat's active vault | bot state |
| `/undo` | revert the last capture, task, or attachment made from this chat within 7 days, all or nothing, if every file is byte-for-byte as the capture left it (a note an mdbase collection manages is restored or removed through a validated mdbase write, like the capture); each capture reply carries an Undo button that works only while its capture is the chat's latest | bot state + `run_chat_undo` |
| `/help` | list commands (also registered with `setMyCommands`) | — |

Replies and captions are routed before anything is captured:

- A text reply to one of the bot's messages acts on what that message stands for (a reminder,
  a created task, a "Later…" prompt, a delivered hub post). When the bot no longer knows (the
  target expired after 30 days, or the state is on another device), it says so and saves
  nothing, so an answer meant for an agent or a reminder never lands in the inbox note. A reply
  starting with `/` is a command; a reply to the person's own message is ordinary input.
- A text reply to a hub post or to a compose prompt is posted, and acknowledged with a 👍
  reaction on the person's message (`setMessageReaction`; a text confirmation only when the
  reaction fails).
- A photo, file, audio or voice message sent as a reply to a hub post is uploaded to the hub's
  blob store as the person (at most 4 MB, refused before downloading when larger) and posted in
  the thread with it attached; the caption is the body, or "📎 <name>" / "🎙 Voice message". A
  voice message in a vault with `[bot] hub_transcription = true` is transcribed with the device's
  transcription service first and shown back with **Post** (posts "🎙 (transcribed) <text>"
  with the recording) and **Discard**. One sent as a reply to a compose prompt, or to a bot
  message the bot cannot place, is refused, not captured; one sent as a reply to a reminder or
  task is captured as usual.
- A caption starting with `/` is neither run nor captured; the bot asks for the command as text.

Delivered hub posts are cards (`docs/specs/hub-attention.md` §7.2) sent with explicit
`entities`, never a parse mode, so an agent's text cannot become markup: a bold first line with
the priority badge, the sender's stamped grant name (session label in italics) and the vault;
`Thread:` and the title (one line, leading emoji dropped, at most 60 characters); the body's
Markdown converted to entities (`vulcan-daemon/src/telegram_bot/markdown.rs`) in one expandable
quote, cut at a paragraph boundary with "… continues in the app" to fit Telegram's 4096 UTF-16
units. Links are `text_link` entities followed by their ASCII host (⚠ for punycode), user info
dropped, bidirectional and zero-width characters stripped, only `http(s)`, and links to the
listener's own origin only below its `/app/`; `[[wikilinks]]` become app links when the vault's
named remote has an `https` public URL. Entities never split a character; a cut drops a link
rather than show it without its host; at most 90 body entities are sent. If Telegram refuses a
card (HTTP 400), it is sent again without the Open button (when the error names a button) or
without the body's formatting, then without both; a card refused even then is dropped and logged,
and delivery goes on with the next post (the post stays in the app). Link previews are off. A
`/`, `@` or `#` after anything but a letter, digit or `_` in agent text (code included; for `/`,
not after `/`, `<` or `>`) is followed by a zero-width joiner, so nothing in a post is a
command, mention or hashtag to tap. Choice buttons appear only when the card shows the title
and body whole. The Open button uses the vault's named remote with an `https` public URL. Only `expects_reply` posts carry a reply
hint. Buttons: choices (when the card shows the whole post), Mute, Remind me, and `Open ↗`, a
URL button to `<public_url>/app/<vault>/hub/post/<id>` when the vault has an `https` public URL.

Delivery (`docs/specs/chat-interface.md` §7) sends everything the feed holds, but only posts
whose feed item says `for_you` (a direct thread, or one the person posted in) and `high` or
`urgent` posts notify; the rest go with `disable_notification`, as do subscribed vault changes.
In the bot user's `quiet_hours` (`HH:MM-HH:MM`, device time, may run over midnight) only urgent
posts notify; sending `urgent` is a profile capability (`hub = { urgent = true }`) with its own
hourly limit, so an agent cannot buzz at will. Each post has two buttons:

- **🔕 Mute** offers to mute its thread or its sender (an agent's grant, or `human:<name>`) for
  7 days, in the bot's state (`hub_mutes`). A muted post is skipped, not queued: it stays in
  `/inbox`, the web app and `vulcan hub inbox`. A mute never holds back an urgent post or a
  question in a direct thread. `/unmute` lifts one.
- **⏰ Remind me** offers 1 hour, 3 hours or 9:00 tomorrow (device time). When due, the post is
  sent again with "⏰ Reminder ·" before its header (and the same buttons and reply target), and
  the first message is edited to a one-line stub. It does not mark anything unread.

A question with `choices` (agent-hub spec §4) gets one `→ <choice>` button per row above Mute
and Remind me, only when its message shows the whole title and body. A tap edits the message to
"Answering “<choice>”…" with **Undo**, keeps the pending answer in the bot's state
(`hub_choices`), and posts it with `Hub::answer` on the first poll round 5 seconds later, then
edits the message to "✅ Answered “<choice>”." (or the hub's refusal). Undo restores the message
and its buttons. A reminder resends a post with choices but leaves the first message as it is.

When the bot first delivers a person's vault (a new device, or a person newly mapped), it
starts at the hub's end and, if anything is unread, says so once ("N unread: /inbox").

Every write goes through the ordinary write path, so the mutation scheduler, auto-commit, and Git
sync apply. Replies confirm the target note path. Errors are sanitized: no stack traces, tokens, or
absolute paths.

## Reminders

### Syntax

| Source | Syntax |
| --- | --- |
| TaskNotes | frontmatter `reminders:` (already parsed and evaluated) |
| Inline, canonical | `- [ ] Call X ⏰ 2026-11-07 10:00` |
| Inline, also parsed | `(@2026-11-07 10:00)` (obsidian-reminder), `[remind:: 2026-11-07T10:00]` |
| Due-date fallback | `📅 2026-11-07` fires at `default_time` when `due_dates = "notify"` |

Writes from Vulcan (snooze) use the canonical `⏰` form. Unparseable reminder values produce
diagnostics.

TaskNotes dates and times without a zone (`scheduled: 2026-11-08T12:00`) are wall-clock times in
`tasks.reminders.timezone`, as TaskNotes reads them in the device's timezone; an explicit offset is
honored. A relative reminder whose anchor is a bare date fires relative to `default_time`, not
midnight. A TaskNotes reminder whose time is before the task's `dateCreated` was never missed and is not
planned. `/task` adds `tasknotes.task_creation_defaults.default_reminders`, so a default reminder
`0 minutes before scheduled` makes `/task call Anna tomorrow 10:00` remind at 10:00.

### Occurrence identity

`occurrence_id = blake3(domain ‖ task key ‖ reminder id ‖ notify instant in UTC)`, reported by
`tasks reminders`; the bot ledger keys it by vault. The task key is `tasknote:<path>` for TaskNotes,
otherwise `id:<🆔>`, `block:<path>#<block id>`, or `text:<path>:<hash of the task title>` (the text
without Tasks annotations, Dataview fields, reminder forms, and block id). Completing a recurring
inline task moves its `⏰` with its other dates. Editing the text of a task that has no ID therefore makes a new
occurrence. Vulcan never writes IDs only to make reminders work.

### Delivery

- The `telegram-bot` service plans, once a minute, the open reminders of each vault for each
  allowlisted user with `reminders = true`, through that user's permission guard, so a user is
  never told about a note they may not read. Planning first proves the cache fresh or scans
  incrementally. A vault whose index the daemon's index consumer reports fresh is planned from
  the index without that proof, and only when its scan generation, its configuration, the user's
  entry, or the local date changed, or the plan is an hour old; an idle daemon then neither walks
  the vault nor opens its cache. Due occurrences are checked on every poll cycle (at most about
  8 s apart), so a reminder arrives within seconds of its time and edits in the vault take effect
  within a minute.
  A plain timer loop was chosen over a wakeable sleep: the poll loop already wakes that often and
  this keeps the Telegram client and ledger on one thread.
- Reminders are delivered only after a successful `getUpdates`: a device in conflict with another
  poller of the same bot sends nothing, so two devices never deliver the same reminder.
- The device-local ledger (`daemon/bot.sqlite`, table `reminders`) is keyed by chat, vault, and
  occurrence id and stores the task key, task reference, path, message text, notify instant,
  state (`sending`, `open`, `expired`, `resolved`), and message id. An entry is written as
  `sending` before each send; a send that failed or was interrupted is retried after a minute, so
  a duplicate message is preferred over a lost reminder. A 403 (the user blocked the bot) records
  the entry as expired instead of retrying. Expired and resolved entries are pruned after 60 days;
  open ones are kept.
- Missed occurrences inside `catch_up_window` are sent, marked `(late)` when more than 5 minutes
  behind. Older ones are recorded as expired and not sent.
- Message: `⏰ <task title>`, the note path (unless `title_only` applies, by the first matching
  `privacy_overrides` glob or else `privacy`), and the notify time in the vault's reminder
  timezone, with buttons `Done`, then one per snooze option (`Snooze 1h`, `Tomorrow`). Buttons are
  offered only when the user's profile may write the task's note.

### Calendar and contact sources

Sources with `[integrations.routes.<name>.reminders]` add their reminders to the same plan and
ledger, on the route's owner device, for users their `recipients` name and whose profile may read
the source; their reused plans also depend on each such source's generation. Their occurrence ids
are `pim:<source>:<uid>:<start>:<rule>`, their messages start with `📅` or `🎂` and have no
buttons, and a moved or removed event resolves its message with "Moved to <time>." or "No longer in
the calendar: cancelled or removed." The contract is in
[Calendars and contacts](calendars-and-contacts.md#reminders) (Implementation notes).

### Resolution

Every cycle compares open ledger entries with the latest plan. An entry whose occurrence is no
longer planned, because its task was completed, cancelled, rescheduled, or deleted by any other
means, has its message edited (losing any buttons) to add "Next reminder: <time>." when the task
still has a later reminder, or "No longer open: completed, cancelled, or removed." otherwise. A
vault whose plan fails is skipped, so a broken config never resolves its messages.

### Actions

A button carries `callback_data = "r:<ledger row id>:<index>"` (≤ 64 bytes), where the index
names one of the actions recorded with the ledger entry when it was sent. The path, vault, task,
and action come only from the ledger, never from the callback. A press is accepted only from the
chat the reminder was sent to, only for an open entry, and only for an offered action; anything
else answers "This reminder is no longer open." It is acknowledged with `answerCallbackQuery`
either way. The action re-plans the vault through the user's guard and acts on the task of the
recorded occurrence id, so a moved line or an edited vault never redirects it.

| Action | Effect |
| --- | --- |
| `done` | the existing completion path, including recurrence (a recurring task completes the occurrence the reminder belongs to) |
| `<duration>` | set the remind time to now + duration, rounded up to the minute (TaskNotes: add an absolute reminder described "Snoozed"; inline: replace `⏰`, `(@…)`, or `remind::` with `⏰`, or add it) |
| `tomorrow` | next day at `default_time` in the vault timezone |

Snooze is the reusable `vulcan-app` workflow `apply_task_snooze_with_guard`, under the same
mutation permit, cache refresh, and auto-commit as other bot writes. The message is then edited to
show the outcome and loses its buttons, the entry is resolved, and the vault is re-planned at once
so a snoozed reminder arrives on time. A task that already changed results in a no-op that says
so.

## Telegram transport

- A minimal first-party client (`vulcan-daemon::telegram_api`) over blocking reqwest, since the
  service runs on its own thread like the other workers. Redirects are disabled. Methods: `getMe`,
  `getUpdates` (long poll, 8 s so shutdown is prompt, `allowed_updates = ["message",
  "callback_query"]`), `sendMessage`, `editMessageText`, `answerCallbackQuery`, `sendDocument`,
  and `setMyCommands`; `getFile` arrives with attachments (slice 6). No bot framework dependency.
- Plain-text messages only, clipped to Telegram's 4096 characters. No parse mode, so vault text
  can never be misread as markup.
- Only private chats are served; messages in groups and from bots are ignored.
- Buttons carry `a:<token>`, an opaque id of an action stored in `bot.sqlite` for 30 days and
  bound to the chat it was sent to. A token pressed in another chat, or expired, answers "This
  button has expired." A Done button's token is removed once it ran.
- Errors shown to users have the vault's absolute path removed.
- The update offset is persisted after each update is handled, so a crash re-delivers at most
  the update in flight.
- Rate limits: honor `retry_after` on 429. Outgoing messages are serialized per chat.
- The token never appears in logs, status, or errors: request errors drop their URL, and the
  client's `Debug` output redacts it.
- Outbound access to the Bot API is consented to by the device configuration itself, like webhook
  alert sinks; vault permission profiles govern what users' commands may do in vaults, not the
  daemon's own transport.
- Exponential backoff (to 60 s) on network errors, `retry_after` on 429, 30 s on a 409 conflict.
  A 401 (revoked token) stops the service with a visible failure instead of retrying forever; the
  host's bounded restart policy then gives up.

## State

All bot state is device-local, outside `cache.db` and outside sync, in `daemon/bot.sqlite`:
the update offset, per-chat active vault, and button actions (slice 3); the reminder ledger
(slice 4); and the last capture for `/undo` (slice 6): each written file's path, its content
before (absent when the capture created it; notes over 1 MB are not kept), and a hash of its
content after. It also keeps the day each digest was last sent and, for 30 days, what a reply to a
bot message acts on (a created task, or a "Later…" question about a reminder). The service also
writes
`daemon/telegram-bot.json`: state (`starting`, `polling`, `backoff`, `rate_limited`, `conflict`,
`failed`, `stopped`), bot username, last poll, last error, handled updates, reminders sent, and
ignored senders. It is rewritten when any of these change except the last poll, which alone
refreshes it every 5 minutes: often enough for the 10-minute stale-status hint.

## CLI

Bot configuration lives with the other device-local daemon settings:

- `vulcan daemon config set-telegram-bot [--token-env NAME] [--api-base URL]`: enable the bot;
  existing users are kept. `clear-telegram-bot` removes the section and its users.
- `vulcan daemon config set-bot-user ID --wiki NAME… [--default-wiki NAME] [--profile NAME]
  [--reminders]`: add or replace a user. Wikis must be registered. `remove-bot-user ID`.
- `vulcan daemon bot-status`: configuration, whether the token variable is set (reading
  `daemon.env`), users, the service's last state, including ignored sender ids, which is how a
  new user finds their numeric id, reminder ledger counts by state, and `hints`
  (`telegram_bot_hints`): the token variable unset, no users, a `conflict` state (another host
  polls the token), a `polling` status older than 10 minutes, mdbase validation problems found in
  a vault, or status and ledger state on a host with no bot configured, naming the files to
  delete when the bot moved away.
- `vulcan tasks reminders [--upcoming 24h]`: the planner, with `source`, `task`, `task_key`, and
  `occurrence_id` per row (slice 1).
- A separate ledger listing command was dropped: `bot-status` shows the counts and
  `vulcan tasks reminders` shows what is planned.

All of them support `--output json` and the config commands `--dry-run`. A separate `bot test`
command was dropped: messaging the bot and checking `bot-status` covers it.

## Slices

1. **Inline reminder syntax and planner** in core and app; inline reminders in `vulcan tasks reminders`.
2. **Chat command layer** in `vulcan-app::chat`: parser, capture, `/task`, `/today`, `/find`,
   `/note`, and `/vault`, tested without Telegram.
3. **Telegram service**: client, polling, allowlist, rendering, and state, tested against a fake
   Bot API server; `vulcan daemon config` bot commands and `vulcan daemon bot-status`.
4. **Reminder delivery**: timer, ledger, catch-up, and resolution edits.
5. **Reminder actions**: done and snooze, ledger-gated.
6. **Attachments and `/undo`**, skills and user guide (`docs/guide/chat-bot.md`).

## Tests

- Planner: TaskNotes, inline `⏰`, `(@…)`, `remind::`, due-date fallback on and off, DST gap,
  timezone, recurrence, and identity stability across line moves.
- Command layer: each command against fixture vaults, permission denial for writes outside the
  profile, and unknown commands.
- Telegram service against a local fake Bot API: allowlist (silent drop), 409 conflict, 401 stop,
  429 `retry_after`, offset persistence across restart, and callback validation (wrong chat,
  stale entry, unoffered action).
- Reminder lifecycle: send → done via button → Markdown updated; send → completed elsewhere →
  message edited; crash before `message_id` is recorded → resend; catch-up window.
