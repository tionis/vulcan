# Notifications over email and Home Assistant

Status: design in progress, 2026-12-28, worked out with Eric step by step. Nothing here is
implemented. Brief: Grimoire task `vulcan-email-notifications-design` (parent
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
   notification record (kind, level, subject, body, actions, dedupe key, reply target) to one
   durable outbox; one router applies policy; each channel is implemented once.
2. **Delivery policy in core.** Levels, quiet hours and mutes move out of the Telegram bot into
   the notification layer and are honoured by every channel. This takes the delivery-policy part
   of hub-attention S4 forward; ask defaults and holds stay with S4, on hold.
3. **Cross-channel settlement.** A settled ask is cleared or marked settled on every channel that
   carried it; follow-ups stop.
4. **One sending device per vault**, named in the vault configuration.
5. **Ingress for other services.** An authenticated endpoint through which Alertmanager (via
   Gandalf), n8n and CI send notifications through the same routing and channels.
6. **Detail per channel and kind** (full, title, minimal), generalizing `telegram_detail`, since
   email and push carry text off the host.

Follow-on slices: escalation to another channel when an urgent item is not acknowledged; one
digest across sources for low-priority kinds. Out of scope: a notification history page; the
chat bot's conversational features (their fate is part of migration, §8).

Also agreed as gaps to close (proposed 2026-12-28): a watchdog for the pipeline itself, test, status
and doctor commands, mail threading and filter headers, outbox hygiene, and limits for outside
senders. Presence-aware routing through Home Assistant is a follow-on slice; routing is per person
from the start, with nothing designed for people other than Eric.

## 3. The pipeline and the channel boundary

```
hub feed ─┐
reminders ─┤                    ┌─ email
sync/route ├─► outbox ─► router ┼─ home assistant
ingress ───┘  (sender device)   ├─ webhook / ntfy / command / desktop
                                └─ telegram (migration only)
```

### 3.1 The notification record

Every producer writes the same record:

| Field | Meaning |
|---|---|
| `id` | ULID |
| `dedupe` | producer key; a second record with the same key is dropped (sync notice id, hub event position, reminder occurrence, ingress fingerprint) |
| `settles` | optional key of the thing whose settlement clears it (an ask id, a reminder occurrence, a sync problem, an ingress alert) |
| `person` | a `[hub.humans]` name |
| `vault` | the vault it belongs to |
| `kind` | `ask`, `message` (a post addressed to the person or a reply in their thread), `watch` (a post in a subscribed thread), `reminder`, `sync`, `route`, `external` |
| `level` | `alert`, `notify`, `silent`, `feed` (hub-attention §5.1) |
| `subject`, `body` | sanitized title (at most 120 characters) and Markdown body, from producer fields, length-capped |
| `link` | deep link into the web app, when `public_url` exists |
| `actions` | §5.1 |
| `reply_to` | thread, post, ask or task a text reply goes to |

Producers keep their own logic and only change where they write:

- **Hub:** one feed cursor per person, as the Telegram and webhook workers keep today; the level
  comes from the fixed table of hub-attention §5.2.
- **Reminders:** the chat bot's planner and its `bot.sqlite` occurrence ledger, no longer tied to
  a successful Telegram `getUpdates`.
- **Sync and route alerts:** the `ProblemTracker` and its policy are unchanged; its notices
  become records (`sync` and `route`, `alert` for a paused branch or an identity failure,
  otherwise `notify`, recoveries `silent`).
- **Ingress** (§3.5).

### 3.2 The outbox and the sending device

The outbox is a device-local SQLite database on the sending device (`daemon/notify.sqlite`), never
in the vault and never in the rebuildable cache. One row per record and one per (record, channel)
delivery with attempts, next attempt, last error and the channel's reference (message id, HA tag),
using the backoff of today's alert ledger (30 s doubling to 1 h). Action tokens are stored hashed.
Bodies are dropped seven days after every delivery settled; rows are kept 30 days.

Exactly one device sends for a vault: `[notifications] sender` in the vault config names it by
its device name (12.15). Other devices' daemons produce nothing; a CLI run on another device that
would notify (a direct `sync run`) keeps using its local desktop or Termux notice only. A daemon
whose device is not the sender reports that in `vulcan notify status` instead of sending.

### 3.3 Policy

Applied in order to each record and person:

1. **Mutes** (thread, sender, kind), stored as hub records (`attention.muted`, hub-attention §5.3)
   so every surface honours them. Permission asks are never muted.
2. **Routing** (§4) picks the channels for the kind.
3. **Quiet hours**: inside them every level but `alert` is delivered without sound (email is
   unaffected; HA uses its silent form).
4. **Budget** (hub-attention §5.3): at most 6 sounding notifications per 10 minutes per person
   across channels; beyond that they go silent and one "N more need you" follows at the window's
   end. `alert` and permission asks are exempt.

`feed` records go nowhere but the web app.

### 3.4 Channels

```rust
trait NotifyChannel {
    fn capabilities(&self) -> ChannelCapabilities; // buttons, text reply, update/clear, formats
    fn send(&self, rendered: &Rendered) -> Result<ChannelRef, DeliveryError>;
    fn clear(&self, reference: &ChannelRef) -> Result<(), DeliveryError>; // optional
}
```

`DeliveryError` distinguishes retryable (network, 5xx, 429), configuration (401, 403, bad
recipient: no retry, shown in status) and content (rejected payload: resent once in the plainest
form). The trait is synchronous (blocking HTTP and SMTP); the daemon runs it in
`spawn_blocking`. The renderer is shared and sanitizes once; channels choose plain text, Markdown
or HTML from it and apply the person's `detail` (§4).

**Settlement:** when a `settles` key settles (an ask answered anywhere, a reminder done, a sync
problem recovered, an ingress alert resolved), the router clears it on every channel that can
clear (HA by tag, Telegram by editing), stops re-sends, and sends nothing new by email.

### 3.5 Ingress for other services

`POST <endpoint>/notify` on the daemon's REST listener, authenticated by a per-source token
configured device-locally. Each source has a name, the person it notifies, the highest level it may
use and a rate limit (default 30 an hour). It accepts a small JSON body (`subject`, `body`, `level`,
`link`, `dedupe`, `resolved`) and Alertmanager's webhook format directly, so Alertmanager needs no
bridge; `resolved` settles the earlier record with the same dedupe key. Records from ingress are
kind `external` and carry only Open and Acknowledge, never actions that act elsewhere.

### 3.6 Operations

- `vulcan notify test --person eric --channel email|ha [--kind ask]` sends a sample with working
  actions that only answer themselves.
- `vulcan notify status` shows the sender, each channel's health (last success, last error, the HA
  websocket state), and pending and failed deliveries; it replaces `vulcan daemon alert-status`.
- `vulcan doctor` checks that the sender device exists, that every person's routes name
  configured channels, that SMTP accepts the login, that the HA token works, and that the sending
  domain publishes SPF, DKIM and DMARC records.
- **Watchdog:** the sending daemon pings a configured heartbeat URL every 5 minutes with the
  outbox's health; the monitor alerts on a missing ping through a path that does not depend on
  Vulcan (§9).

## 4. Routing and configuration

What is routed where lives in the shared vault config; how channels are reached, with their
credentials, lives in the sender's `daemon.toml`. A new `[notifications]` section is used instead
of `[hub.humans.*]`, because older versions reject unknown keys there and reminders and sync alerts
are not hub concepts; people are still named by their `[hub.humans]` names.

```toml
# .vulcan/config.toml (synced)
[notifications]
sender = "citadel"

[notifications.people.eric]
email = "eric@example.org"
home_assistant = ["mobile_app_pixel"]   # notify services
time_zone = "Europe/Berlin"
quiet_hours = "23:00-07:00"
detail = "full"                          # full | title | minimal

[notifications.people.eric.routes]       # kind → channels
ask      = ["home_assistant", "email"]
message  = ["home_assistant"]
watch    = []
reminder = ["home_assistant"]
sync     = ["email"]
route    = ["email"]
external = ["home_assistant", "email"]
```

```toml
# daemon.toml on the sender
[notifications.email]
host = "smtp.example.org"
port = 587                               # STARTTLS; 465 for implicit TLS
username = "vulcan"
password_env = "VULCAN_SMTP_PASSWORD"
from = "Vulcan <vulcan@notify.example.org>"

[notifications.home_assistant]
url = "https://ha.example.org"
token_env = "VULCAN_HA_TOKEN"

[notifications.ingress.alertmanager]
person = "eric"
token_env = "VULCAN_NOTIFY_ALERTMANAGER_TOKEN"
max_level = "alert"
heartbeat_url = "…"                      # under [notifications], not per source
```

- Unrouted kinds go nowhere but the web app. Without a `routes` table nothing is sent.
- A level shows inside each channel: in the email subject and headers (§6.2), as HA priority and
  interruption level (§7.1).
- Quiet hours move from the bot's per-user setting to the person, because one device sends.
- Existing webhook, ntfy, command and desktop sinks are channels too and can be named in routes
  (`webhook:<name>`); `[hub.humans.<name>] delivery` keeps working until migration ends (§8).

## 5. Interactivity

### 5.1 Actions and tokens

A notification record carries a short list of actions, built only from validated fields, never
from agent or vault text (hub-attention §7.1): answer with a choice, snooze, mute, mark done,
acknowledge, open, and reply with text. Each channel renders what its capabilities allow (§3) and
falls back to an **Open** link to the web app for the rest.

When a channel sends a notification, the core issues one opaque, unguessable token per action,
bound to the person, the channel, the notification and the action, with an expiry, and stores it
in the outbox. This generalizes the bot's `ChatAction` ledger. Channels return only a token (plus
text for a reply); the core resolves it as the person with `via = <channel>` and calls the same
hub, task and snooze operations whatever the channel. The ask state machine's first-answer-wins
rule settles races between channels.

### 5.2 Home Assistant return path

The daemon keeps a websocket connection to Home Assistant's API (outbound from the sending host,
the same direction as sending) and subscribes to `mobile_app_notification_action` events; the
action id is the token. Nothing has to be configured in Home Assistant and Citadel needs no
inbound route. A press while the connection is down is lost; the person presses again or uses
Open. The `@hass` agent is not in the action path; a kind can be routed to it as a hub post (for
example to announce on speakers).

### 5.3 Email links

A link in a mail never acts on a plain GET, because mail scanners and link previews open links.
Each link opens a small web page with one confirming POST. Which actions need a signed-in session
and which only the token plus confirmation is settled with replies (step 3). Reply by mail is
§6.3.

### 5.4 What each channel may do

Extends today's `PERMISSION_VIAS` (web, telegram) to a tier per action:

| Action | Web | Home Assistant | Email |
|---|---|---|---|
| snooze, mute, done, acknowledge | yes | yes | yes, by confirmed link |
| answer a question or decision | yes | yes | confirmed link or reply (step 3) |
| permission ask | yes | Deny and Open; Allow only with an explicit opt-in | Open only |

Lock-screen actions on Android work without unlocking and iOS can require authentication only per
action, so Allow from Home Assistant is opt-in.

### 5.5 Other integrations

Channels declare capabilities (button count, text reply, update or clear, formatting, urgency
mapping), and the router degrades by them, as connector descriptors do in
`vulcan-app/src/integrations/connectors.rs`. First-party channels are email, Home Assistant, and
the existing webhook (JSON, ntfy), command and desktop sinks; Telegram stays only for the
migration. The webhook channel gains the action-token callback, so n8n or another bridge can build
a further channel (Matrix, Signal, …) without new Rust code.

## 6. Email channel

### 6.1 Sending

SMTP submission only (STARTTLS on 587 or implicit TLS on 465, with authentication), through a
synchronous SMTP client. An HTTP mail API is not supported: every provider offers SMTP, and the
command sink covers anything special.

Each message is `multipart/alternative`: plain text and HTML rendered from the sanitized
Markdown, with no remote images, no tracking, and links shown with their host as on Telegram. The
`Open` link and action links (§5.3) are at the top for asks.

### 6.2 Subject and headers

- Subject: `[<level tag>] <Kind>: <subject> · <vault>`, with the tag only for `alert`
  (`[urgent]`) and `silent` (`[fyi]`): `[urgent] Ask: Allow pushing the resolver fix? · grimoire`.
- `X-Vulcan-Kind`, `X-Vulcan-Level`, `X-Vulcan-Vault`, and `List-Id: <kind>.<vault>.vulcan` for
  filters and push rules.
- Threading: one hub thread is one mail thread. The first mail for a thread gets a stable
  `Message-ID` derived from the thread id; later mails set `In-Reply-To` and `References` to it.
  Reminders and alerts thread by their `settles` key.

### 6.3 Replies (step 3)

*Proposed:* the `Reply-To` of a mail that accepts replies is `<local>+<token>@<reply domain>`,
where the token is the reply action's token (§5.1). The daemon reads a dedicated mailbox over IMAP
(IDLE, with a poll every few minutes as fallback). A reply is accepted only when:

1. the token resolves, is unexpired and belongs to the person;
2. `From` is the person's configured address, and the receiving server's `Authentication-Results`
   (only the header added by the configured `authserv-id`) shows DMARC pass for that domain;
3. its `Message-ID` was not processed before (kept in the outbox for the token's lifetime).

The text above the first quote marker (`On … wrote:`, `>` lines, a signature `-- `) is posted to
the token's thread as the person with `via = email`; an empty result is rejected with a short
bounce. A reply answers an open `question` and posts text to other asks, as replies do on every
surface (hub-attention §4.4). Permission asks never take mail replies. Attachments are ignored in
the first version. Rejected mail is moved to a folder, never answered beyond the one bounce.

## 7. Home Assistant channel

### 7.1 Sending

`POST <url>/api/services/notify/<service>` with the long-lived token, once per service listed for
the person. The payload:

- `title` (the subject), `message` (plain text, cut at a paragraph boundary to about 1,000
  characters, with "… continues in the app"), per `detail`.
- `data.tag` = the record id, so a later `clear_notification` with that tag removes it, and
  `data.group` = the vault.
- `data.clickAction` / `data.url` = the deep link.
- `data.actions`: up to three, Open first when the actions do not fit; the action id is the token;
  a reply action uses the text-input behavior.
- Level: `alert` → Android `priority: high`, `ttl: 0` and a dedicated notification channel
  (`vulcan-alert`) that the person may let through Do Not Disturb, iOS `interruption-level:
  time-sensitive`; `notify` → defaults; `silent` → Android channel `vulcan-silent` with low
  importance, iOS `passive`. Critical alerts are not used.

A successful service call means Home Assistant accepted the message, not that the phone showed it:
companion-app push goes through Firebase (Android) or Apple's service unless the app runs in local
push mode on the home network.

### 7.2 Actions back

§5.2: a websocket subscription to `mobile_app_notification_action`; the event's `action` is the
token and `reply_text` the text of a text-input action.

### 7.3 Failure and fallback

When a delivery to Home Assistant fails with a retryable error, it is retried with backoff; if it
has not succeeded within 2 minutes for `alert` and `notify` records (30 minutes for others), and
the person has an `email` address, the router sends the record by email as well, marked "(sent by
email because Home Assistant was unreachable)", unless the routes already include email. A
configuration error (401, unknown service) falls back at once and shows in status and doctor.

## 8. Migration off Telegram (step 3)

*Proposed:* the new pipeline is built beside the existing Telegram paths; Telegram is not ported
into it. Kinds move one at a time by adding them to the person's routes, while a temporary
per-kind switch turns the old Telegram path off for that kind:

1. `sync` and `route` (low risk, no actions).
2. `reminder` (Done, Snooze and Tomorrow as HA actions and email links).
3. `message` and `watch`.
4. `ask` (needs the HA return path; permission asks per §5.4).
5. `external`, once ingress exists, then Gandalf and n8n move their own Telegram senders over.

After all kinds have run on the new channels for a few weeks, the Telegram notification paths
(hub cards, reminders, sync alerts, the pinned Needs me message) are removed. The conversational
bot (capture, `/task`, `/find`, …) is a separate decision (§10).

## 9. Infrastructure requirements (for Gandalf)

Requirements only; the provider is Gandalf's choice.

**Mail**
- A sending domain or subdomain with SPF, DKIM and DMARC (`p=quarantine` or stricter) aligned
  for the `From` address.
- An SMTP submission account for the sending host, credentials delivered to `daemon.env`.
- For replies: a reply address that accepts plus-addressing (`<local>+<token>@…`) or a catch-all
  into one mailbox, reachable over IMAP from the sending host, on a server that evaluates DKIM and
  DMARC and adds `Authentication-Results` with a known `authserv-id`.
- Eric's own address must send DKIM-signed, DMARC-aligned mail (it is checked on replies).

**Home Assistant**
- HA reachable from Citadel over HTTPS with a stable URL (VPN or reverse proxy), for both REST
  and the websocket API.
- A long-lived token for a dedicated HA user that may call the notify services and subscribe to
  `mobile_app_notification_action` (check whether a non-admin user may subscribe to that event).
- On the phone: the `vulcan-alert` notification channel allowed through Do Not Disturb, if wanted.

**Other**
- A heartbeat monitor that alerts when the sender stops pinging, through a path that does not use
  Vulcan.
- Alertmanager (and n8n) pointed at `<endpoint>/notify` with their own tokens.

## 10. Open questions for Eric

*Filled after review.*


## 11. Decisions

- **2026-12-27, Eric:** full migration of owner notifications off Telegram onto his own
  infrastructure, email and Home Assistant (from the brief).
- **2026-12-28, Eric:** the inventory in §1 is complete.
- **2026-12-28, Eric:** scope as in §2: items 1–6 in the design, escalation and a cross-source
  digest as follow-on slices, a history page and the chat bot's conversational features out. The
  delivery-policy part of hub-attention S4 goes ahead despite the S4 hold.
- **2026-12-28, Eric:** interactivity as in §5: channel-neutral actions with per-action tokens;
  the Home Assistant return path over its websocket API, not an automation or `@hass`; email links
  confirm with a POST and never act on a GET; permission asks from Home Assistant allow Deny by
  default and Allow only with an opt-in, and from email only Open; capability descriptors and a
  generic webhook channel instead of more native channels.
