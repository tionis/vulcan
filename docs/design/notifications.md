# Notifications over email and Home Assistant

Status: design in progress, 2026-12-28, worked out with Eric step by step and revised after two
rounds of review (architecture, security, fact-check against the code and Home Assistant's
documentation). Nothing here is implemented. Brief: Grimoire task `vulcan-email-notifications-design` (parent
`notifications-to-email`). Eric decided on 2026-12-27 to move every notification that reaches him
on Telegram onto his own infrastructure, email and Home Assistant, and to retire Telegram for
them.

Sections marked *proposed* await Eric's decision; §10 lists the open questions and §11 records each decision.

## 1. How it works today

Three pipelines reach a person, each with its own worker, ledger, configuration and rendering.
There is no channel trait and no attention-level type; the levels of
[`hub-attention.md`](../specs/hub-attention.md) §5 exist only in the spec (S4 and S5 are on hold
since 2026-12-19).

### 1.1 Hub delivery

- **Telegram bot** (`vulcan-daemon/src/telegram_bot/hub.rs`, `hub_asks.rs`, `hub_commands.rs`,
  `render.rs`, `markdown.rs`). Polls each person's hub feed (`vulcan-app/src/hub/feed.rs`) every
  5 s, up to 20 events per person and vault, for vaults whose `[hub.humans.<name>] delivery`
  contains `telegram` or `telegram:*`. Sends post cards (Mute, Remind me, Open) and ask cards (one
  button per answer, Snooze 1 h, Open); edits settled cards to one line, re-sends a card pending
  12 h once, keeps a pinned "Needs me (n)" message, and serves `/asks /post /inbox /hub /unmute`.
  Whether a message sounds is decided in the bot (`delivery()` in `hub.rs`) from ask state,
  priority, mutes (bot state, 7 days) and quiet hours (one range per bot user in `daemon.toml`).
- **Hub webhooks** (`vulcan-daemon/src/hub_delivery.rs`). A webhook sink with `hub_human` and
  the `hub` event, named as `webhook:<sink>` in the person's `delivery`, receives the person's feed
  in order, at least once, as CloudEvents JSON or ntfy, with `Idempotency-Key`, an optional bearer
  token and an optional HMAC `Vulcan-Signature`. The ntfy priority comes from post priority, not
  attention levels.
- **Agent-facing paths**, not notifications for people: SSE `<endpoint>/events`, doorbells and
  `vulcan hub channel` (whose permission relay turns tool approvals into permission asks for a
  person).
- **Limits:** an agent may send 12 posts an hour that reach a person, 120 overall, 2 urgent.

### 1.2 Reminders and the chat bot

`worker.telegram-bot` ([`chat-bot.md`](../specs/chat-bot.md), `vulcan-daemon/src/telegram_bot.rs`,
`vulcan-app/src/chat/`) delivers task reminders (Done, Snooze, Tomorrow buttons that write back to
Markdown), calendar and birthday reminders from `[integrations.routes.*.reminders]`, a daily
digest of tasks and reminders, and vault validation alerts every 15 minutes, through a ledger in
`daemon/bot.sqlite`. Reminders are sent only after a successful `getUpdates`, so they go out from
whichever device polls Telegram. The same bot is a conversational interface (capture, voice,
`/task /today /due /find /note /qa /daily …`), which is not notification.

### 1.3 Sync and route alerts

`vulcan-daemon/src/alert_delivery.rs` delivers sync notices (failed, conflicted, paused,
recovered, reminded every 24 h while open; [`sync-notices.md`](../specs/git-sync/sync-notices.md))
and integration route results through a closed `DeliverySink` enum: `Desktop`, `Webhook` (JSON or
ntfy format), `Command` (an absolute program receiving JSON on stdin) and `Telegram` (sync events
only, to bot users with `alerts = true`). Delivery is durable: a ledger of at most 512 records,
backoff from 30 s to 1 h, dedupe by notice id. Termux jobs and failed self-updates also call
`termux-notification` or `notify-send` directly.

### 1.4 Configuration and replies

- **Vault:** `[hub.humans.<name>] delivery = ["web", "telegram", "webhook:<sink>"]`, plain
  strings each worker matches itself.
- **Device (`daemon.toml`):** `[bot.telegram]` (token, Telegram user ids, quiet hours,
  `reminders`, `alerts`, `digest`, `hub_human`) and `[notifications]` (webhook and command sinks).
  Secrets are always environment variable names (`token_env`, `secret_env`).
- **Replies:** only private chats from allowlisted numeric Telegram ids. The person acts as
  `HubCaller::for_person(…, "telegram", …)` with grant name `telegram@<device>`, bounded by their
  profiles. Buttons carry an opaque ULID token stored with its chat (`ChatAction`, 30 days); a
  press calls `answer_ask` and offers a 5 s Undo. Replying to a card posts to its thread, and a
  text reply answers an open `question`. Permission asks are answerable only via `web` or
  `telegram` (`PERMISSION_VIAS` in `vulcan-app/src/hub/asks.rs`, `APPROVING_VIAS` in
  `vulcan-app/src/hub/channel.rs`).

### 1.5 Outside Vulcan

No CI notices go through Vulcan and there is no Alertmanager integration; Eric's n8n workflow
forwards webhooks to Telegram on its own. No SMTP, IMAP or Home Assistant code exists; JMAP is
used only to wake CalDAV/CardDAV sync.

## 2. Scope

In this design (Eric, 2026-12-28):

1. **One notification pipeline.** Hub delivery, reminders, sync and route alerts all write one
   notification record to a durable outbox; one router applies policy; each channel is
   implemented once.
2. **Delivery policy in core.** Levels, quiet hours and mutes move out of the Telegram bot into
   the notification layer and are honoured by every channel. This takes the delivery-policy part
   of hub-attention S4 forward; ask defaults and holds stay with S4, on hold.
3. **Cross-channel settlement.** A settled ask is cleared or marked settled on every channel that
   carried it; follow-ups stop.
4. **One sending device** for the vault-wide producers, named in the vault configuration (§3.2).
5. **Ingress for other services.** An authenticated endpoint through which Alertmanager (via
   Gandalf), n8n and CI send notifications through the same routing and channels.
6. **Detail per channel** (full, title, minimal), generalizing `telegram_detail`, since push
   carries text off the host (narrowed from per channel and kind after review).

Follow-on slices: escalation to another channel when an urgent item is not acknowledged; one
digest across sources for low-priority kinds. Out of scope: a notification history page; the
chat bot's conversational features (their fate is part of migration, §8).

Also proposed as gaps to close (2026-12-28): a watchdog for the pipeline itself, test, status and
doctor commands, mail threading and filter headers, outbox hygiene, and limits for outside senders. Presence-aware routing through Home Assistant is a follow-on slice; routing is per person
from the start, with nothing designed for people other than Eric.

## 3. The pipeline

```
hub feed ────────┐  (sender)
task reminders ──┤
route reminders ─┤  (route owner)      ┌─ email
route results ───┼──► outbox ─► router ┤
sync notices ────┤  (each device)      └─ home assistant
ingress ─────────┘  (endpoint host)
```

The pipeline has exactly two channels, email and Home Assistant. The existing hub webhooks
(an ordered machine feed), the alert ledger's webhook, ntfy, command and desktop sinks, and
Telegram stay on their own paths, unchanged until migration removes Telegram (§8).

### 3.1 The notification record

| Field | Meaning |
|---|---|
| `id` | ULID |
| `dedupe` | producer key that includes the occurrence (hub event position, reminder occurrence, sync notice id, ingress fingerprint plus firing start); a duplicate of an unsettled record is dropped, and records that never settle (`message`, `watch`) dedupe for their row's lifetime |
| `settles` | optional key whose settlement clears the record (ask id, reminder occurrence, sync problem, ingress alert) |
| `person` | a `[notifications.people]` name (§4); no hub is required |
| `vault`, `kind`, `level` | kinds below; levels `alert`, `notify`, `silent`, `feed` (hub-attention §5.1) |
| `subject`, `summary`, `body` | from producer fields only: the subject at most 120 characters; the summary is hub-rethink H2's `summary` where it exists, else the first paragraph cut at 280 |
| `link` | deep link into the web app (`public_url`) |
| `actions` | §5.1 |
| `reply_to` | thread, post, ask or task for a text reply |

Kinds and where today's items go:

| Today | Kind | Default level |
|---|---|---|
| ask to the person | `ask` | `notify`; `alert` if urgent; `ack` asks `silent` |
| post addressed to the person, reply in their thread | `message` | `notify` |
| post in a subscribed thread | `watch` | `silent` |
| task, calendar and birthday reminders | `reminder` | `notify` |
| daily task digest | `digest` | `silent` |
| vault validation alerts (every 15 minutes) | `validation` | `notify`, once per new problem, not every 15 minutes |
| sync notices, route results | `sync`, `route` | `notify`; paused branch and identity failures `alert`; recoveries `silent` |
| other services | `external` | as sent, at most `notify` unless the source may alert (§3.5) |
| pinned "Needs me" message | none: the web app's Needs me page; HA and email carry each ask | |
| self-update failure, Termux job notices | none: stay local (`notify-send`, `termux-notification`) | |

Ask groups (hub-rethink §6) carry their title, count and Open, never answer buttons.

### 3.2 Which device sends

Each producer already has an owning device, and records are produced and sent there; each such
device has its own outbox and its own channel credentials in `daemon.toml`:

- **Hub feed and task reminders:** the vault's `sender` (`[notifications] sender` in the vault
  config), with the semantics of a route's `owner_device`: a device id from `vulcan device show`
  or a `VULCAN_RUNNER` name, checked the same way. The sender must hold the hub store (the hub host,
  or a device reaching the hub through PicoMQ or `[hub.remote]`).
- **Calendar and birthday reminders, route results:** the route's `owner_device`, as today.
- **Sync notices:** each device for its own clone, as today. A device without email or HA
  credentials keeps only its desktop or Termux notice. Until migration ends, sync notices go both
  through the old alert ledger's sinks and the outbox; `vulcan daemon alert-status` stays beside
  `vulcan notify status`.
- **Ingress:** the device serving the endpoint (§3.5).

`vulcan doctor` warns when the sender is not the hub host or when a route owner that produces
reminders has no channel configured. On the usual setup (Citadel holds the hub and owns the
routes) everything sends from Citadel.

The outbox is a device-local SQLite database (`daemon/notify.sqlite`), never in the vault or the
cache: one row per record and one per (record, channel) delivery with attempts, next attempt, last
error and the channel's reference (HA tag, `Message-ID`), retried with the alert ledger's backoff
(30 s doubling to 1 h). Bodies are dropped 7 days after delivery; rows and tokens live 30 days.

### 3.3 Policy

1. **Routing** (§4) picks channels by kind; `feed` and unrouted kinds reach only the web app.
2. **Mutes:** a thread or a sender, for 7 days, set by a Mute action and kept in the sender's
   outbox (mutes concern hub records only, which the sender produces). Permission asks are never muted. (Mutes as hub stream records stay S4 work.)
3. **Quiet hours:** one range per person in the vault config; inside it everything but `alert`
   goes without sound (HA's silent form; email unaffected). This amends hub-attention §5.3, which
   kept quiet hours device-local: they belong to the person, whichever device sends.

No separate budget: agents are capped at 12 posts an hour to a person (`[hub.limits]`), ingress
per source (§3.5), and `validation` fires once per new problem.

### 3.4 Channels

```rust
trait NotifyChannel {
    fn capabilities(&self) -> Capabilities;  // buttons, text_reply, clear: three booleans
    fn send(&self, notification: &Rendered) -> Result<ChannelRef, DeliveryError>;
    fn clear(&self, reference: &ChannelRef) -> Result<(), DeliveryError>;
}
```

`DeliveryError` is retryable (network, 5xx, 429) or configuration (401, 403, unknown service or
recipient: not retried, shown in status). The trait is synchronous; the daemon calls it in
`spawn_blocking`. The renderer is shared and sanitizes once (§6.2, §7.1); each channel applies the
person's `detail` for that channel (§4).

**Settlement:** when a `settles` key settles anywhere, the router clears the record on HA (best
effort: iOS may not clear for an app not used recently), stops re-sends, and sends no mail.
Actions and deliveries never move hub read state; opening a link in the web app does.

### 3.5 Ingress for other services

`POST <endpoint>/notify/<vault>` on the MCP HTTP listener (the one already behind the HTTPS
proxy; the daemon's REST API is loopback only). Authenticated by a vault API token with a new
`notify` scope, sent only as `Authorization: Bearer`. A source is the token's name; per token:
the person, `may_alert` (default false: records are capped at `notify`) and a rate limit (30 an
hour). Body: `subject`, `body`, `level`, `link` (https only), `dedupe`, `resolved`; Alertmanager's
webhook JSON is also accepted, so it needs no bridge. `resolved` settles the earlier record.
Records are labelled `External (<source>)` and carry only Open and Acknowledge.

### 3.6 Operations

- `vulcan notify test --person eric --channel email|home_assistant [--kind ask]` sends a sample
  whose actions answer only themselves.
- `vulcan notify status`: the device's role (sender, route owner), channel health (last success,
  last error, HA connection), pending and failed deliveries.
- `vulcan doctor`: sender and route owners as above, routes naming configured channels, SMTP login,
  HA token and notify services.
- **Watchdog:** outbox health (oldest undelivered record, failing channels) is reported on the
  daemon's existing `/health`, which is loopback only, so the scraper runs on the sending host;
  Gandalf's monitoring alerts through a receiver that does not use Vulcan (§9).

## 4. Routing and configuration

What is routed where lives in the shared vault config; how channels are reached, with
credentials, lives in each sending device's `daemon.toml`. People are declared in
`[notifications.people]`, named like `[hub.humans]` entries when a hub exists. This amends
hub-attention §5.3 and §7.2, which placed static policy and `telegram_detail` under
`[hub.humans.<name>.attention]` (never implemented).

```toml
# .vulcan/config.toml (synced)
[notifications]
sender = "citadel"

[notifications.people.eric]
email = "eric@example.org"
home_assistant = ["mobile_app_pixel"]    # notify services
home_assistant_users = ["8f2c…"]         # HA user ids whose presses count (§5.2)
time_zone = "Europe/Berlin"
quiet_hours = "23:00-07:00"
detail = { email = "full", home_assistant = "title" }   # full | title | minimal

[notifications.people.eric.routes]       # kind → channels
ask      = ["home_assistant", "email"]
message  = ["home_assistant"]
reminder = ["home_assistant"]
digest   = ["email"]
validation = ["email"]
sync     = ["email"]
route    = ["email"]
external = ["home_assistant", "email"]
```

```toml
# daemon.toml on a sending device; beside the existing [notifications] keys
[notifications.email]
host = "smtp.example.org"
port = 587                               # STARTTLS; 465 implicit TLS
username = "vulcan"
password_env = "VULCAN_SMTP_PASSWORD"
from = "Vulcan <vulcan@notify.example.org>"

[notifications.home_assistant]
url = "https://ha.example.org"
token_env = "VULCAN_HA_TOKEN"
```

- `detail` defaults to `full` for email and `title` for HA, because HA push leaves the house
  through Firebase or Apple (§7.1) and email stays on Eric's infrastructure.
- Reminder recipients (`[integrations.routes.*.reminders] recipients`, today a `hub_human` name or
  a numeric Telegram id) become person names; the reminder, mute and action tables keyed by
  `(platform, chat_id)` in `bot.sqlite` are re-keyed by person for the new path.
- The daemon's existing `[notifications] reminders` key is the sync-notice reminder flag and is
  unrelated to the `reminder` kind; the reference documentation says so.

## 5. Interactivity

### 5.1 Actions and tokens

A record carries a short list of actions, built only from validated fields (hub-attention §7.1):
answer with a choice, snooze, mute, done, acknowledge, open, reply with text. Each channel renders
what its capabilities allow and falls back to Open.

Each sent action gets an opaque random token (128 bits, case-insensitive alphabet), bound to the
person, channel, record and action. It expires when its record settles or after 30 days. The
channel returns only the token (plus text); the core resolves it as the person with `via = email`
or `via = home_assistant` and calls the same hub, task and snooze operations as Telegram does
today (`answer_ask`, reminder done and snooze). `via_of`, `PERMISSION_VIAS` and `APPROVING_VIAS`
learn the new vias. First answer wins across channels, as today.

### 5.2 Home Assistant return path

*Revisit (§10, question 1).* A press raises `mobile_app_notification_action` in HA with the token
as `action`, any typed text as `reply_text`, and the pressing app's owner as `context.user_id`
(set by the companion app's webhook). HA lets only admin users subscribe to that event type over
the websocket API. Two ways back:

- **(a) Websocket, as decided.** The sender subscribes with an **admin** long-lived token. Nothing
  is set up in HA, there is no endpoint or extra credential, and the sender sees when the
  connection is down: while it is, HA notifications carry Open only, and asks still pending when it
  recovers are re-sent (Android dismisses a notification when an action is tapped, so a lost press
  cannot be repeated). The cost: that token in `daemon.env` can control the whole house.
- **(b) An HA automation** on that event posts `action`, `reply_text` and
  `trigger.event.context.user_id` to `<endpoint>/notify/<vault>/ha-actions`, authenticated with a
  vault API token of its own scope (not `notify`), kept in HA's `secrets.yaml`. The HA token stays
  non-admin (notify services only). The costs: an automation, an endpoint and a credential; Vulcan
  cannot see a failed POST, so an ask still pending an hour after it was sent is re-sent once; and
  whoever holds the token (any HA admin, any agent with the HA MCP server) can assert any user id.
  So under (b) Allow on a permission ask is never offered from HA.

Either way a press counts only when its token resolves, was issued for the HA channel, and
`context.user_id` is one of the person's `home_assistant_users`: HA automations, admins and MCP
clients can fire the same event, and tokens appear on HA's event bus and in traces. Replayed
presses are harmless (first answer wins; tokens expire on settlement).

### 5.3 Email links

*Revisit (§10, question 2).* A link never acts on a plain GET (mail scanners open links). The
decided design opens a confirm page with one POST; the review proposes Open only in the first
version. Confirm pages, if kept: token in the form, `Cache-Control: no-store`,
`Referrer-Policy: no-referrer`, no external resources; permission asks never.

### 5.4 What each channel may do

| Action | Web | Home Assistant | Email |
|---|---|---|---|
| snooze, mute, done, acknowledge | yes | yes | confirm page (if kept) |
| answer a question or decision | yes | yes | confirm page or reply (if kept) |
| permission ask | yes | Deny and Open; Allow only with an opt-in, only with return path (a), and then with `authenticationRequired` (device unlocked) | Open only |

### 5.5 Further channels

A third channel implements `NotifyChannel`. A generic webhook channel with an action callback (for
n8n bridges to Matrix or Signal) is *revisited* in §10, question 3.

## 6. Email channel

### 6.1 Sending

SMTP submission only (587 STARTTLS or 465 TLS, authenticated) with a synchronous client (`lettre`);
no HTTP mail API. Each message is `multipart/alternative`, plain text and HTML from the sanitized
Markdown: raw HTML in bodies is escaped, links are `https:` or `mailto:` only and shown with their
host, no remote images, no tracking. Asks put Open (and actions, if kept) at the top.

### 6.2 Subject and headers

- Subject: `[urgent] ` for `alert`, `[fyi] ` for `silent`, then `<Kind>: <subject> · <vault>`;
  external records `External (<source>): …`. Subject and vault have CR, LF, other control and bidi
  characters removed; the library encodes them (RFC 2047).
- `X-Vulcan-Kind`, `X-Vulcan-Level`, `X-Vulcan-Vault`, `List-Id: <kind>.<vault>.vulcan`.
- Threading: one hub thread is one mail thread (a stable `Message-ID` from the thread id;
  `In-Reply-To` and `References` on later mails); reminders and alerts thread by `settles` key.

### 6.3 Replies by mail

*Revisit (§10, question 2): a later slice, if at all.* If built: `Reply-To:
<local>+<token>@<reply domain>`; the sender reads one mailbox over IMAP (IDLE, poll fallback),
remembering processed mail by UID and UIDVALIDITY. A reply is accepted when the token resolves to
the person and `From` is the person's address (plus DMARC pass in the topmost
`Authentication-Results`, if the mail server provides it); the text above the quote is posted to
the token's thread with `via = email`, answering an open `question` as replies do elsewhere
(hub-attention §4.4). Never for permission asks. Nothing is ever bounced: rejected mail moves to a
folder.

## 7. Home Assistant channel

### 7.1 Sending

`POST <url>/api/services/notify/<service>` with the token, once per service listed for the
person:

- `title` (the subject), `message` (the summary, or the title only under `detail = "title"`).
  A message that equals an Android companion command (`clear_notification`, `remove_channel`,
  `TTS`, …) or starts with `command_` gets a visible prefix.
- `data.tag` = record id (replace and clear), `data.group` = vault, `data.clickAction` (Android)
  and `data.url` (iOS) = the deep link, https only.
- `data.actions`: up to three on Android (Open first when they do not fit); `action` = token; a
  reply uses `behavior: textInput`.
- Level: `alert` → Android `priority: high`, `ttl: 0`, channel `vulcan-alert` (which Eric may let
  through Do Not Disturb), iOS `interruption-level: time-sensitive`; `notify` → defaults;
  `silent` → channel `vulcan-silent` with low importance, iOS `passive`. No critical alerts.

A successful call means HA accepted the message. Companion push goes through Firebase or Apple
(as plain text, at most 500 cloud pushes per device per day) unless the app uses local push on the
home network.

### 7.2 Failure and fallback

A retryable failure (including 429 from the push cap) is retried; if the record has not been
delivered within 2 minutes and the person has an email address not already in the route, it is
sent by email marked "sent by email because Home Assistant was unreachable". A configuration error
falls back at once and shows in status. The fallback covers HA being down, not the phone or the
push relay, which is why asks route to both channels by default.

## 8. Migration off Telegram (step 3)

*Proposed:* the pipeline is built beside the Telegram paths, which are not ported. Kinds move one
at a time by adding them to the person's routes; while a kind is routed, the old Telegram path
skips it:

1. `sync`, `route`, `validation`, `digest` (no actions).
2. `reminder` (Done, Snooze, Tomorrow as HA actions).
3. `message`, `watch`.
4. `ask` (needs the HA return path).
5. `external`; then Gandalf and n8n move their own Telegram senders to the ingress.

After a few weeks with every kind on the new channels, the Telegram notification paths (hub
cards, reminders, sync alerts, the pinned Needs me message) are removed. The conversational bot is
§10, question 4.

## 9. Infrastructure requirements (for Gandalf)

Requirements only; the provider is Gandalf's choice.

**Mail (sending)**
- A sending domain or subdomain with SPF, DKIM and DMARC aligned for the `From` address.
- An SMTP submission account for each sending device (normally Citadel only), credentials in
  `daemon.env`.

**Mail (replies, only if §6.3 is built)**
- A reply address with plus-addressing or a catch-all into one mailbox, reachable over IMAP from
  the sender; a server that strips incoming `Authentication-Results` carrying its own
  `authserv-id`.

**Home Assistant**
- HA reachable from Citadel over HTTPS (VPN or reverse proxy).
- A long-lived token: for a non-admin user that may call the notify services, or an admin token if
  the websocket return path is kept (§10, question 1: an admin token in `daemon.env` controls the
  whole house).
- With the automation return path: Citadel's endpoint reachable from HA, and the automation's
  shared secret.
- On the phone: the `vulcan-alert` channel allowed through Do Not Disturb, if wanted; local push
  enabled at home, if wanted.

**Monitoring**
- Scrape the sender's `/health` from the sender itself (loopback only) and alert on a stale outbox or a down daemon through a receiver
  that does not use Vulcan (for example Alertmanager's own email receiver).
- Alertmanager (and n8n) sending to `<endpoint>/notify/<vault>` with `notify` tokens.

## 10. Open questions for Eric

1. **HA return path** (revisits a decision; §5.2). (a) Websocket with an admin HA token on
   Citadel, as decided: simplest, sees outages, permits the Allow opt-in; the token controls the
   house. (b) An HA automation posts presses to an endpoint with a scoped token; the HA token stays
   non-admin, but presses can be forged by anyone with HA admin or the HA MCP server, lost presses
   are only caught by a re-send after an hour, and Allow is never offered from HA. The reviewers
   split: the architecture review prefers (a), the security review (b). *Recommended: (a)*, since
   agents with HA admin rights already exist through the HA MCP server, so the admin token adds
   little new reach while (b) adds machinery and loses Allow; choose (b) if an admin token on
   Citadel is unacceptable to you.
2. **Email interactivity** (revisits a decision). (a) Confirm-page links in the first version, as
   decided. (b) Open only at first; confirm pages and replies by mail later, if HA buttons and the
   web app leave a gap. *Recommended: (b).*
3. **Generic webhook channel with action callback** (revisits a decision). (a) Build it with the
   first channels. (b) Defer it until a bridge is wanted; the trait keeps a third channel cheap.
   *Recommended: (b).*
4. **The conversational Telegram bot** after migration. (a) Keep capture and commands as they are,
   without notifications, until a replacement exists; the bot then keeps its poller and allowlist,
   so Telegram is retired for notifications only. (b) Remove the bot with the notification paths.
   (c) Keep Telegram as an optional third channel. *Recommended: (a).*
5. **Migration approach.** (a) Beside the old paths, kind by kind (§8). (b) Port Telegram into the
   pipeline first. *Recommended: (a).*
6. **Changes from review to confirm.** The gaps proposed in §2 (watchdog through `/health`,
   `notify test|status`, doctor checks, mail headers and threading, outbox retention, ingress
   limits); detail per channel rather than per channel and kind; no sound budget; mutes as 7-day
   thread and sender mutes in the outbox rather than hub stream records; sync notices sent from
   each device, the hub feed and task reminders from `sender`, route reminders from the route
   owner. *Recommended: accept.*

## 11. Decisions

- **2026-12-27, Eric:** full migration of owner notifications off Telegram onto his own
  infrastructure, email and Home Assistant (from the brief).
- **2026-12-28, Eric:** the inventory in §1 is complete.
- **2026-12-28, Eric:** scope as in §2: items 1–6 in the design, escalation and a cross-source
  digest as follow-on slices, a history page and the chat bot's conversational features out. The
  delivery-policy part of hub-attention S4 goes ahead despite the S4 hold.
- **2026-12-28, Eric:** interactivity as in §5: channel-neutral actions with per-action tokens;
  the Home Assistant return path over its websocket API, not an automation or `@hass` (reopened
  after review: §10, question 1); email links confirm with a POST and never act on a GET
  (reopened: §10, question 2); permission asks from Home Assistant allow Deny by default and Allow
  only with an opt-in, and from email only Open; capability descriptors and a generic webhook
  channel instead of more native channels (the webhook channel reopened: §10, question 3).
