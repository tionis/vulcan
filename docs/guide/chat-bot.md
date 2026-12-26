# Telegram chat bot

The daemon can host a small Telegram bot for you and the people you allow. From a phone you can
capture notes, photos, and voice messages, create and complete tasks, search and read notes, and
receive reminders with Done and Snooze buttons. Everything the bot writes goes through the same
workflows, permission checks, and auto-commit as the CLI, so it syncs like any other edit.

The bot is deterministic: it runs commands, it does not chat. It runs on one device, the one whose
daemon holds the bot token, and needs no server or relay besides Telegram itself.

The full contract is in [`docs/specs/chat-bot.md`](../specs/chat-bot.md).

## Set it up

1. Create a bot with [@BotFather](https://t.me/BotFather) (`/newbot`) and copy its token.
2. Store the token where only the daemon reads it, in `~/.config/vulcan/daemon.env` (mode `0600`):

   ```sh
   echo 'VULCAN_TELEGRAM_BOT_TOKEN=123456:ABC...' >> ~/.config/vulcan/daemon.env
   chmod 600 ~/.config/vulcan/daemon.env
   ```

   The token never goes into configuration; Vulcan stores only the variable's name.
3. Enable the bot and restart the daemon:

   ```sh
   vulcan daemon config set-telegram-bot --dry-run
   vulcan daemon config set-telegram-bot
   vulcan daemon stop && vulcan daemon start --detach
   ```

4. Send your bot any message, then look up your numeric Telegram id. The bot ignores unknown users
   without replying, but counts them:

   ```sh
   vulcan daemon bot-status
   ```

5. Allow yourself, naming the registered vaults you may use:

   ```sh
   vulcan daemon config set-bot-user 123456789 --wiki notes --wiki rpg \
     --default-wiki notes --profile bot-capture --reminders
   ```

   Allowlist changes take effect without a restart.

Only one device may poll a given bot. If two devices are configured with the same token,
`bot-status` shows `conflict` on one of them and that device delivers nothing.

## Permissions

Each user's commands run with the permission profile named by `--profile`, which defaults to
`readonly`. It is resolved from the built-in and device-local profiles only, and it must stay
within each vault registration's `permissions_profile`; a wider profile is refused with an error.

A narrow profile for capture is a good choice. In the vault's device-local `config.local.toml`:

```toml
[permissions.profiles.bot-capture]
read = "all"
write = { allow = ["note:Inbox.md", "folder:Journal/**", "folder:TaskNotes/**", "folder:Attachments/**"] }
```

Reminders only mention notes the user may read, and reminder buttons appear only when the user may
write the task's note.

## Commands

| Send | What happens |
| --- | --- |
| any text | captured to the inbox, or to today's daily note with `bot.default_capture = "daily"` |
| a lone link | captured as `[Page title](url)` when your profile allows the network access (`bot.link_titles`) |
| a photo, file, voice message, audio, or video | saved under `bot.attachment_folder` and captured as an embed, with the caption as text (files up to 20 MB); voice messages also get a transcript when [transcription](#voice-transcription) is set up |
| `/task <text>` | a TaskNotes task with natural-language dates (`/task call Anna tomorrow 10:00`), or an inline task in the inbox with `bot.task_target = "inline"` |
| `/daily <text>` | appended to today's daily note |
| `/qa [choice] [text]` | run an imported QuickAdd capture or template choice by name (`/qa Log slept well`); `/qa` alone lists them |
| `/agenda [day]` | the [daily digest](#alerts-and-the-daily-digest) for any day, across all your vaults, with Done buttons: `/agenda`, `/agenda tomorrow`, `/agenda friday`, `/agenda 2026-12-04`. Another day shows tasks late or due by then, its daily note's schedule, its reminders, and the week after it |
| `/today`, `/due [days]` | open tasks due or scheduled by then, each with a Done button |
| `/reminders [24h]` | upcoming reminders |
| `/find <words>` | search results, each with a button that sends the note |
| `/note <path or title>` | the note's text, or the file when it is long |
| `/undo` | revert the last capture, task, or attachment from this chat, if nothing changed it since; replies to captures also carry an Undo button |
| `/post [address] [message]` | message the [agent hub](#agent-hub-messages) of the active vault: `/post` alone shows buttons for what you may post to, `/post @dispatcher` asks for the message, `/post @dispatcher the build is red` posts at once. The first line is the title when there are several |
| `/inbox` | your unread hub threads, with buttons to read a thread, answer a waiting question and mark them read (`/inbox <text>` still captures the text) |
| `/hub` | one line per vault: unread hub messages, questions waiting on you, your scheduled posts |
| `/asks` | the asks waiting for you in every vault, with a button that sends each card again |
| `/unmute` | lift a hub mute |
| `/vault [name]` | show or switch the vault this chat works in |
| `/help` | the command list |

Vault settings live in `.vulcan/config.toml`:

```toml
[bot]
default_capture = "inbox"           # inbox | daily
task_target = "tasknotes"           # tasknotes | inline
attachment_folder = "Attachments"
link_titles = true                  # fetch the title of a link sent on its own
daily_heading = "## Notes"          # daily captures go at the end of this section (created if missing)
daily_format = "- {time} {text}"    # default "{text}"; also {date} and {datetime}
```

Daily captures (free text with `default_capture = "daily"`, and `/daily`) are written with
`daily_format` under `daily_heading`, or at the end of the note when no heading is set. `{time}` is
`HH:mm` (`templates.time_format`) and all placeholders use the vault's reminder timezone, the same
clock that decides which day's note is "today". `/undo` removes the entry again.

### QuickAdd choices

Choices imported with `vulcan config import quickadd` can run from the chat. `/qa` lists them;
`/qa <name> <text>` runs the choice whose name the message starts with (case doesn't matter, and the
longest name wins, so `/qa Log work fix it` picks "Log work" over "Log"). The rest of the message
is `{{VALUE}}`.

- A capture choice renders its target (`{{DATE:...}}` tokens work), creates the note when the choice
  says to, and adds its format as a line, after the configured heading, at the top, or at the end.
  Task choices add `- [ ]`.
- A template choice creates `<first folder>/<file name format>` from its template. It never
  overwrites an existing note. `{{VALUE}}` in the template body takes the same text as the file
  name. The template's folder must be one of your template folders
  (`templates.obsidian_folder`, `templates.templater_folder`, or `quickadd.template_folder`).
- Choices that need an editor are refused with a reason: capturing to the active file, picking a
  file or folder, and macros.

Replies carry an Undo button like other captures.

### Voice transcription

Voice messages can be transcribed by any OpenAI-compatible speech-to-text service: OpenAI itself,
or a local server such as faster-whisper-server or LocalAI. Set it up on the device that runs the
bot:

```sh
vulcan daemon config set-transcription --base-url https://api.openai.com/v1 \
  --model whisper-1 --api-key-env OPENAI_API_KEY [--language de]
```

Put the key in `~/.config/vulcan/daemon.env` (`OPENAI_API_KEY=...`). The key is never stored in
the configuration. Leave out `--api-key-env` for a local server without a key; HTTP is allowed
only to localhost. The setting applies to the next voice message, with no restart needed.

The transcript is captured next to the recording (`- Buy milk and eggs. ![[Attachments/voice-….ogg]]`)
and shown in the reply. If transcription fails, the recording is still saved and the reply says
why. Your recordings go to that service, so pick one you trust. `clear-transcription` turns it off.

Voice messages sent into [hub threads](#agent-hub-messages) are not transcribed unless the vault
opts in, since a hub post is not a private capture:

```toml
# .vulcan/config.toml
[bot]
hub_transcription = true
```

## Reminders

Users set up with `--reminders` receive the reminders of their vaults: TaskNotes reminders and
inline reminders such as `- [ ] Call the bank ⏰ 2026-11-07 10:00` (see `vulcan tasks reminders`).
They arrive within seconds of their time. A reminder whose task is completed or rescheduled
elsewhere has its message updated.

The buttons write back to the vault:

- **Done** completes the task, including the right occurrence of a recurring task.
- **Snooze 1h** and **Tomorrow** move the reminder: an inline task's `⏰` is rewritten, a TaskNotes
  task gains a reminder described "Snoozed".
- **Later…** asks when; answer with a time, or reply to the reminder itself (see below).

```toml
[bot.reminders]
catch_up_window = "24h"               # reminders missed for longer, e.g. while the device was off, are skipped
snooze_options = ["1h", "tomorrow"]   # at most three
privacy = "full"                      # full (title and path) | title_only

[[bot.reminders.privacy_overrides]]
glob = "GM/**"
privacy = "title_only"
```

Reminder times are read in `tasks.reminders.timezone`, or the device's timezone when unset.

A task created with `/task` has a date, not a reminder. To be reminded at a task's time, give new
tasks a default reminder in the vault configuration:

```toml
[[tasknotes.task_creation_defaults.default_reminders]]
id = "at-time"
type = "relative"
related_to = "scheduled"   # or "due", whichever your natural-language dates fill
offset = 0
unit = "minutes"
direction = "before"
```

`/task call Anna tomorrow 10:00` then reminds at 10:00, and the reply shows the date and reminder
it understood. A task with a date but no time is reminded at `tasks.reminders.default_time` (09:00
by default). A reminder that was already due when its task was created, such as a 09:00 default
reminder on a task created at noon and scheduled for today, is not sent. Reminders are added when a task is created,
so existing tasks keep theirs. Inline tasks use `⏰` instead (see above).

### Calendar and birthday reminders

Calendar and contact sources (webcal, CalDAV, CardDAV routes; see
[Information hub](information-hub.md#reference-source)) can remind through the bot as well. This is
off by default, since phones already ring for their own alarms; turn it on per source:

```toml
[integrations.routes.personal.reminders]
mode = "rules"               # "none" (default), "alarms", "rules"
rules = [
  { before = "15m", kinds = ["timed"] },
  { at = "08:00", kinds = ["all_day"] },
]
recipients = ["eric"]        # hub_human names or Telegram ids; empty means every user with --reminders

[integrations.routes.people.reminders]   # a CardDAV address book
mode = "rules"
rules = [{ at = "08:00", kinds = ["birthday"] }]
```

- `alarms` mirrors the events' own `DISPLAY` and `AUDIO` alarms (up to a week ahead) and skips
  alarms a client already dismissed (`ACKNOWLEDGED`).
- `rules` reminds `before` an item starts (the duration syntax of `snooze_options`) or `at` a local
  time on its day, for the `kinds` listed (`timed`, `all_day`, `birthday`; every kind of the source
  when unset). `task` is accepted for CalDAV task lists, which do not remind yet.
- A user receives a source's reminders only when their profile may read the source
  (`sources.read`), and only from the daemon on the route's `owner_device`, so two devices never
  both remind.

The messages carry the event's title, source and location (only the title with
`privacy = "title_only"`) and its time, and have no buttons. Each is sent once: a refresh that
renames an event does not resend it; when an event moves or is cancelled after its reminder was
sent, the message says "Moved to …" or "No longer in the calendar", and the moved event is reminded
again at its new time. Reminders that were already due when a source was first loaded (or fully
resynced) are not sent.

## Replying with a time

Reply to one of the bot's messages with a time to act on it:

- to a **reminder**: snooze it to that time. The **Later…** button asks the same question.
- to the **"Task added"** reply: move the task. A TaskNotes task keeps its date field
  (`scheduled` when it has only that, otherwise `due`); its relative reminders follow.

A time is `in 2h`, `90m`, `15:00`, `3pm` (a time already past today means tomorrow), `tomorrow`,
`tomorrow 9:00`, `friday at 10am`, or `2026-11-20 08:30`. A day without a time means
`tasks.reminders.default_time`. Anything that is not just a time changes nothing.

A reply to a bot message is never captured by mistake: when the bot no longer knows what the
message stood for (after 30 days, or when the bot moved to another device), it says so and saves
nothing; send the text again without replying to capture it. A photo or file sent as a reply to
an agent's post is refused too, and so is a photo or file whose caption starts with `/`: send
commands as text.

## Alerts and the daily digest

Two more things the bot can send unprompted, set per user (repeat every flag you want to keep,
since `set-bot-user` replaces the user's entry):

```sh
vulcan daemon config set-bot-user 123456789 --wiki notes --profile bot-capture \
  --reminders --alerts --digest 07:30
```

- `--alerts` sends the daemon's attention alerts for the user's vaults: synchronization that
  failed, needs conflict resolution, or paused. They use the same durable, retried delivery as
  desktop and webhook alerts. Restart the daemon after giving the first user alerts.
  The bot also checks these vaults' mdbase schemas every 15 minutes and sends notes that newly
  fail validation (note, field, and problem), so a broken date or link is found before a Done
  button trips over it. Each problem is sent once; one that is fixed and comes back is sent again.
  `bot-status` then shows a `Hint:` with the count per vault.
- `--digest 07:30` sends one morning message covering all of the user's vaults, with a heading
  per vault when there are several. For each vault it lists:
  - overdue tasks, oldest first, marking those a week or more late with how many days;
  - tasks due or scheduled today;
  - the schedule in today's daily note (`periodic.daily.schedule_heading`);
  - the reminders still to come today;
  - tasks due or scheduled later this week;
  - the open tasks of the task lists (CalDAV `VTODO`) of the calendar sources the profile reads
    that are late or due within the week, in their own "Task lists" section, since they belong to
    the server rather than the vault (no Done buttons for them yet);
  - what was completed yesterday;
  - what was captured yesterday: the entries under `bot.daily_heading` in yesterday's daily note
    (when that is set), and inbox entries that carry yesterday's date (when `inbox.format` has
    `{date}`), without their date and time;
  - how many open entries the inbox note holds.

  A task whose due or scheduled date was moved later at least twice in the last 30 days is marked
  "postponed N×". This is read from the vault's Git history (the commits that removed the task's
  open line and added it back with a later date), so it needs a Git-backed vault with regular
  commits, such as auto-commit or sync, and it ignores recurring tasks, which move on with each
  completion.

  Overdue and due-today tasks get Done buttons. `/agenda` sends the same message on demand, for
  today or another day. Everything is read through the user's permission
  profile, so a vault's digest never shows a note the profile cannot read. Each vault is included
  once a day at or after that time in its reminder timezone; a vault with nothing to report is
  left out, and nothing is sent when no vault has anything.

## Agent hub messages

The bot can deliver the [agent hub](agent-hub.md) to a person: questions and messages
agents address to them, posts in threads they take part in or follow, and the vault changes their
subscriptions match. Map the Telegram user to the hub person with `--hub-human`, and list
`telegram` among that person's deliveries in the vault's shared config:

```sh
vulcan daemon config set-bot-user 123456789 --wiki grimoire --profile agent-hub \
  --hub-human eric
```

```toml
# .vulcan/config.toml
[hub.humans.eric]
delivery = ["web", "telegram"]
```

- Each message is a card: a bold first line with the sender (the stamped grant name, an agent's
  session label in italics) and the vault, then `Thread:` and the thread's title, then the post
  in a quote you can tap to expand. The post's Markdown is shown formatted: bold, italic,
  strikethrough, code and code blocks, links, headings in bold, lists and checkboxes, quotes as
  `▎` lines; a table shows as "table, N rows" and an image as "🖼 name". A long post is cut at a
  paragraph with "… continues in the app". A link shows its host after it (`docs (github.com)`),
  with ⚠ for an international (punycode) host; only `http(s)` links are kept. What an agent
  writes is its message, not an instruction from the bot: it is never formatted as the bot's own
  text, links in it are not previewed, and a command (`/undo`), `@name` or `#tag` in it is not
  something you can tap. Only a question carries a reply hint.
- **Open ↗** opens the post in the web app, when the vault is served by a named remote with an
  `https` public URL; signing in there brings you back to the post. Without one there is no Open
  button, and `[[wikilinks]]` in posts stay plain text.
- Reply to a message to post your answer in its thread, as `human:eric` via `telegram@<device>`.
  The bot reacts to your message with 👍 once it is posted. Reply with a photo, a file or a voice
  message (at most 4 MB) to post it in the thread as an attachment, the caption as its text. With
  `[bot] hub_transcription = true` a voice message is transcribed first and shown back with
  **Post** and **Discard**.
- `/post` starts a thread: pick an address (a role such as `@dispatcher`, a topic or a person;
  the list shows each role's description) and reply to the prompt the bot sends, or type
  `/post <address> <message>`. A typo is an error, never a capture. The bot confirms in a
  message; replying to that message continues the thread. Dismissing the prompt's reply bar
  leaves you in ordinary capture.
- `/inbox` lists up to 10 unread threads, newest first, with the question waiting on you, if
  any. **Answer** asks for your answer, **Read** shows the thread's last five posts (reply to
  that message to post in the thread), and **Mark all read** moves your read position, which
  the web app and `vulcan hub inbox` share, past the threads shown and the vault changes and
  settled asks the reply counts in its "plus …" line. `/hub` counts what is
  waiting in each of your vaults. These work whether or not `delivery` lists `telegram`.
- The user's profile must allow reading the hub (`hub = "read"` or more) for delivery and posting
  (`hub = "post"`) for replies, within the vault registration's limit. The person's own
  `[hub.humans.<name>] profile`, when set, bounds them as well: they get the topics, addresses
  and read paths both profiles allow, and the bot refuses two profiles whose read paths neither
  contains the other. The person must be declared in that vault's `[hub.humans]`.
- The bot serves only hubs stored on its device. A vault whose hub is on another device
  (`[hub.remote]`) gets no hub delivery or replies from this bot.
- Your phone only buzzes for what concerns you: posts in a direct thread or a thread you have
  posted in, and `high` or `urgent` posts. Everything else (topic chatter, subscribed changes)
  arrives silently. Give the bot user quiet hours to keep even those silent at night; only
  urgent posts, which an agent's profile must be allowed to send (`hub = { ..., urgent = true }`,
  at most `[hub.limits] urgent_per_hour`, 2 by default), still buzz:

  ```sh
  vulcan daemon config set-bot-user 123456789 --wiki grimoire --profile agent-hub \
    --hub-human eric --quiet-hours 22:00-07:00
  ```

- **🔕 Mute** under a message mutes its thread, or everything from its sender, in this chat for
  7 days. Muted posts are not sent but stay in `/inbox` and the web app; questions asked of you
  directly and urgent posts still come. `/unmute` lists the mutes with a button to lift each.
- **⏰ Remind me** sends the message again in 1 hour, in 3 hours or tomorrow at 9:00, and shortens
  the first copy to a one-line stub.
- **→ Choices**: when an agent offers answers to its question, each is a button. Tapping one
  shows "Answering …" with **Undo** for about 5 seconds before it is posted as your reply.
- Delivery starts at the hub's end when the bot first sees the person, so old posts are not
  replayed; if something is unread, the bot says so once and points to `/inbox`. Loop
  protection holds back posts after a long run of agent-only posts; the web app and
  `vulcan hub inbox` still show them.

## Status and troubleshooting

`vulcan daemon bot-status` shows whether the token variable is set, the allowed users, the service
state, the last error, ignored senders, and reminder counts. Lines starting with `Hint:` point at
what to fix: a missing token, no users, two devices polling the same bot, a status so old that the
daemon is probably down, or state left on a device after the bot moved to another one (with the
files to delete). `vulcan daemon status` lists the
`worker.telegram-bot` service; without the token it is disabled and names the missing variable.

- **No reply at all**: the sender is not allowlisted (check ignored senders), or the chat is a group.
  The bot answers private chats only.
- **`failed` with "token was rejected"**: the token was revoked or mistyped. Fix `daemon.env` and
  restart the daemon.
- **`conflict`**: another device polls the same bot. Remove it there with
  `vulcan daemon config clear-telegram-bot`.
- **"exceeds this device's limit"**: the user's profile is wider than the vault registration allows.
- **"Not saved: this change would break the note's schema"**: the change would leave the note
  invalid for its mdbase type, so nothing was written. The reply names the note, the field, and the
  problem. Problems a note already had do not block a command or a button such as Done; only
  problems the change itself introduces do, so the bad value came from the command: check what was
  sent (a date, a time). If the input was fine, Vulcan produced the value and it is a bug. Run
  `vulcan mdbase validate` to list notes that are already invalid. When a button fails,
  its pop-up says so and the reason arrives as a message.

Bot state (the update position, each chat's vault, button actions, the reminder ledger, and the
last capture for `/undo`) is device-local in the daemon state directory and never syncs. Losing it
is harmless: old buttons stop working and missed reminders inside the catch-up window are sent.
