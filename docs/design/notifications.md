# Notifications over email and Home Assistant

Status: design agreed, 2026-12-28, worked out with Eric step by step and revised after two
rounds of review (architecture, security, fact-check against the code and Home Assistant's
documentation). Slices 1 to 3 are implemented (2026-12-30, §11.1–§11.3); the rest is not. Brief: Grimoire task `vulcan-email-notifications-design` (parent
`notifications-to-email`). Eric decided on 2026-12-27 to move every notification that reaches him
on Telegram onto his own infrastructure, email and Home Assistant, and to retire Telegram for
them.

§12 records each of Eric's decisions.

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

Also agreed as gaps to close: a watchdog for the pipeline itself, test, status and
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

A press raises `mobile_app_notification_action` in HA with the token as `action`, any typed text
as `reply_text`, and the pressing app's owner as `context.user_id` (set by the companion app's
webhook). The sender keeps a websocket connection to HA's API and subscribes to that event. HA
lets only admin users subscribe to it, so the sender's HA token is an **admin** long-lived token,
kept in `daemon.env` (§9); nothing is set up in HA and Citadel needs no inbound route from it.
(An HA automation posting presses to an endpoint, with a non-admin token, was considered and not
chosen: it adds an automation, an endpoint and a credential, cannot detect lost presses, and lets
anyone holding its credential forge presses.)

A press counts only when its token resolves, was issued for the HA channel, and
`context.user_id` is one of the person's `home_assistant_users`: HA automations, admins and MCP
clients can fire the same event, and tokens appear on HA's event bus and in traces. Replayed
presses are harmless (first answer wins; tokens expire on settlement).

Android dismisses a notification when an action is tapped, so a lost press cannot be repeated.
While the websocket is down, HA notifications carry Open only; asks still pending when it
recovers are re-sent.

### 5.3 Email links

In the first version a mail carries one **Open** link into the web app (sessions persist 30
days) and no other actions. Confirm pages for actions and replies by mail (§6.3) are a later
slice, built only if HA buttons and the web app leave a gap. If built, a link never acts on a
plain GET (mail scanners open links): it opens a page with one confirming POST, the token in the
form, `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, no external resources, and never
for permission asks.

### 5.4 What each channel may do

| Action | Web | Home Assistant | Email |
|---|---|---|---|
| snooze, mute, done, acknowledge | yes | yes | Open (later: confirm page) |
| answer a question or decision | yes | yes | Open (later: confirm page or reply) |
| permission ask | yes | Deny and Open; Allow only with an opt-in, and then with `authenticationRequired` (device unlocked) | Open only |

### 5.5 Further channels

A third channel implements `NotifyChannel`. A generic webhook channel with an action callback (for
n8n bridges to Matrix or Signal) is deferred until such a bridge is wanted.

## 6. Email channel

### 6.1 Sending

SMTP submission only (587 STARTTLS or 465 TLS, authenticated) with a synchronous client (`lettre`);
no HTTP mail API. Each message is `multipart/alternative`, plain text and HTML from the sanitized
Markdown: raw HTML in bodies is escaped, links are `https:` or `mailto:` only and shown with their
host, no remote images, no tracking. Asks put Open at the top.

### 6.2 Subject and headers

- Subject: `[urgent] ` for `alert`, `[fyi] ` for `silent`, then `<Kind>: <subject> · <vault>`;
  external records `External (<source>): …`. Subject and vault have CR, LF, other control and bidi
  characters removed; the library encodes them (RFC 2047).
- `X-Vulcan-Kind`, `X-Vulcan-Level`, `X-Vulcan-Vault`, `List-Id: <kind>.<vault>.vulcan`.
- Threading: one hub thread is one mail thread (a stable `Message-ID` from the thread id;
  `In-Reply-To` and `References` on later mails); reminders and alerts thread by `settles` key.

### 6.3 Replies by mail (later slice)

Built only if wanted after living with the first version. If built: `Reply-To:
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

## 8. Migration off Telegram

The pipeline is built beside the Telegram paths, which are not ported. Kinds move one
at a time by adding them to the person's routes; while a kind is routed, the old Telegram path
skips it:

1. `sync`, `route`, `validation`, `digest` (no actions).
2. `reminder` (Done, Snooze, Tomorrow as HA actions).
3. `message`, `watch`.
4. `ask` (needs the HA return path).
5. `external`; then Gandalf and n8n move their own Telegram senders to the ingress.

After a few weeks with every kind on the new channels, the Telegram notification paths (hub
cards, reminders, sync alerts, the pinned Needs me message) are removed. The conversational bot
(capture, `/task`, `/find`, …) stays as it is, without notifications, until a replacement exists;
it keeps its poller and allowlist, so Telegram is retired for notifications only.

## 9. Infrastructure requirements (for Gandalf)

Requirements only; the provider is Gandalf's choice.

**Mail (sending)**
- A sending domain or subdomain with SPF, DKIM and DMARC aligned for the `From` address.
- An SMTP submission account for each sending device (normally Citadel only), credentials in
  `daemon.env`.

**Mail (replies, only if the later slice of §6.3 is built)**
- A reply address with plus-addressing or a catch-all into one mailbox, reachable over IMAP from
  the sender; a server that strips incoming `Authentication-Results` carrying its own
  `authserv-id`.

**Home Assistant**
- HA reachable from Citadel over HTTPS (VPN or reverse proxy).
- An admin long-lived token for a dedicated HA user (needed to subscribe to
  `mobile_app_notification_action`), delivered to Citadel's `daemon.env` and never to the vault.
  It can control the whole house; Eric accepted that (§12).
- The ids of Eric's HA users whose phones may answer (`home_assistant_users`).
- On the phone: the `vulcan-alert` channel allowed through Do Not Disturb, if wanted; local push
  enabled at home, if wanted.

**Monitoring**
- Scrape the sender's `/health` from the sender itself (loopback only) and alert on a stale outbox or a down daemon through a receiver
  that does not use Vulcan (for example Alertmanager's own email receiver).
- Alertmanager (and n8n) sending to `<endpoint>/notify/<vault>` with `notify` tokens.

## 10. Settled questions

All answered by Eric on 2026-12-28 (§12): the Home Assistant return path is the websocket with an
admin token (§5.2); email carries Open only at first, with confirm pages and replies a later slice
(§5.3, §6.3); the generic webhook channel is deferred (§5.5); the conversational bot stays without
notifications (§8); migration runs beside the old paths, kind by kind (§8); the changes from review
and the gaps in §2 are accepted.

## 11. Implementation slices

1. Record, outbox, router, routes and quiet hours; the email channel (sending only, Open links);
   `notify test|status`; producers `sync`, `route`, `validation`, `digest`; doctor checks.
2. The Home Assistant channel with actions over the websocket, fallback to email, `reminder`.
3. Hub producers `message`, `watch`, `ask`; mutes; settlement; the new vias.
4. Ingress (`notify` token scope, Alertmanager format) and the `/health` outbox report.
5. Removing the Telegram notification paths.

Later, only if wanted: email confirm pages and replies by mail; escalation; a cross-source digest;
presence-aware routing through Home Assistant; a generic webhook channel.

### 11.1 Slice notes

Slice 1 landed on 2026-12-30 (code in `vulcan-app/src/notify/`, `vulcan-daemon/src/notify_worker.rs`
and `vulcan-cli/src/commands/notify.rs`; user guide `docs/guide/notifications.md`). Where this
design was silent, the smallest fitting choice was made:

- **Configuration.** `[notifications.people.<name>]` gained `digest_time` (`HH:MM`, local; 07:00
  when unset), since the record has no digest schedule otherwise. `time_zone` defaults to UTC. A
  local layer adds or replaces whole people. Routes may name `home_assistant` already; the router
  skips it until NTF.2.
- **SMTP.** `[notifications.email]` takes `host`, `port` (465 by default), `security` (`tls`,
  `starttls`, or `none` for loopback hosts only, a local relay or test stand-in; unset means
  STARTTLS on 587 and implicit TLS otherwise), `username` or `username_env`, `password_env`,
  `from` and `timeout_seconds`. The password is only ever read from the environment (`daemon.env`).
  Permanent SMTP answers (5xx: a bad login, an unknown recipient) are configuration errors; 4xx
  answers, timeouts and TLS or network failures are retried.
- **Sync and route producers** are a `notify` sink of the existing alert ledger, present when the
  device has `[notifications.email]`, so they inherit the ledger's durability and dedupe and run
  beside its other sinks. The dedupe key is the notice id (`sync:<notice>`), so a combined network
  notice is one record per person. A fixed notice settles the problem's records not yet sent
  (`settles = sync:<problem>`) and is itself a silent record in the problem's mail thread; a
  reminder is `notify`, never `alert`. Only failed or interrupted route runs and completed runs
  with conflicts become records; a clean run settles the route's earlier records
  (`route:<vault>:<route>`).
- **Validation and digests** run on the vault's `sender` only, with the registration's permission
  profile (as the alert ledger and other daemon work use it), not a per-person profile. Validation
  runs every 15 minutes and keeps the problems already told in the outbox's producer state; the
  digest is the chat bot's agenda rendering, once per local day at or after `digest_time`, and a day
  with nothing on it sends nothing. While a vault routes `validation` or `digest`, the Telegram bot
  skips that kind for it (§8); sync notices go both ways until migration ends (§3.2).
- **Records** carry no `actions` or `reply_to` yet: mail has only Open (§5.3), and the link is the
  vault's page in the web app when a named remote serves it over https.
- **Threading** uses `thread`, else `settles`: the first mail of a thread gets the thread's stable
  `Message-ID` (`<thread-<hash of vault and key>@<from domain>>`), later ones reply to it. Validation
  mails of a vault form one thread.
- **The daemon** runs the sending loop as a thread of the `worker.alert-delivery` service rather
  than a service of its own, since the service graph is at its readiness budget.
- **`notify test`** sends directly, outside the outbox, and records the channel's health;
  `--dry-run` prints the mail. **`notify status --probe`** is the SMTP login check: `vulcan doctor`
  stays offline and reports configuration problems (`notification-config`), the vault's sender
  without a channel (`notify-no-channel`), a channel whose last attempt failed
  (`notify-channel-failing`) and deliveries given up on (`notify-failed-deliveries`). The check
  that the sender holds the hub store waits for the hub producers (NTF.3), and the route-owner check
  for reminders for NTF.2.
- **Dependencies.** `lettre` with rustls, ring and webpki-roots, matching reqwest's TLS stack;
  its `quoted_printable` dependency is 0BSD, which `deny.toml` now allows.

### 11.2 Slice 2 notes

Slice 2 landed on 2026-12-30 (code in `vulcan-app/src/notify/home_assistant.rs` and its `listen`
module, `vulcan-daemon/src/notify_worker/home_assistant.rs` and `reminders.rs`; the guide covers
it). Where this design was silent:

- **Configuration.** `[notifications.home_assistant]` takes `url` (https, or http for a loopback
  host), `token_env` (`VULCAN_HA_TOKEN` when unset), `timeout_seconds` and `allow_permission`, the
  §5.4 opt-in, kept in the device's `daemon.toml` rather than the synced vault config so that a
  vault write cannot enable Allow. People name services without the `notify.` domain.
- **Payload.** Under `title` detail the title is `<Kind> · <vault>` and the message the subject
  (the subject twice would read badly); under `minimal`, `Vulcan` and `<Kind> · <vault>`.
- **Buttons.** "Open first when they do not fit" is read as Open being dropped first, since tapping
  the notification opens the link anyway: a reminder shows Done and the first two snooze options,
  and Later (a text reply) shows only where there is room. Allow carries `authenticationRequired`.
  A token is issued per button and send (a retry issues new ones; the old stay valid until the
  record settles). Tokens are lowercase Crockford base 32.
- **Several services.** A record goes to each of the person's services; one delivery row covers
  them, its reference listing `<service>/<tag>` per service. A service failing while another took
  the record counts as delivered, the failure kept in channel health.
- **Presses.** On success the notification is left dismissed (Android dismisses it on a press) and
  the record settles, which clears it on the person's other phones; an outcome is pushed silently in
  its place only for a test sample, a failure, or a task that changed elsewhere. Acknowledge settles
  any record. Ask answers wait for the hub producers (NTF.3); the HA-side rules for them (§5.4) are
  in place and exercised by `notify test --kind ask`.
- **Withheld buttons.** A delivery sent with Open only while the websocket was down is marked
  withheld and, when presses are heard again, sent again with its buttons if its record is still
  open, for every kind, not only asks.
- **Fallback.** The email fallback is a second delivery row marked as such; Home Assistant keeps
  retrying beside it. It needs `[notifications.email]` on the same device.
- **Reminders.** Planning, catch-up, the late mark and the actions are the chat bot's
  (`chat::reminders`); each person's ledger lives in the outbox. Reminders are read and acted on
  with the vault registration's permission profile (as validation and digests read), with the
  daemon's per-vault mutation permit for writes; people have no profile of their own here. Plans
  are rebuilt every minute (proving the index fresh, which walks the vault; the chat bot's reuse of
  an unchanged plan is not carried over yet). A device that is not the sender plans only the
  sources it owns and leaves task entries alone.
- **Doctor.** The route-owner check NTF.1 left for this slice is `notify-no-channel` on a device
  that owns a route with reminders while people route `reminder` to a channel it lacks;
  `notify-presses-unheard` reports a websocket that is down. `notify status --probe` checks the
  token (`GET /api/`) and that every person's notify service exists (`GET /api/services`).
- **Transport.** The websocket uses tungstenite over rustls with ring and the webpki roots, the
  TLS stack lettre and reqwest already bring; reqwest is now a regular dependency of `vulcan-app`.

### 11.3 Slice 3 notes

Slice 3 landed on 2026-12-30 (code in `vulcan-app/src/notify/hub.rs`,
`vulcan-daemon/src/notify_worker/hub.rs` and the press handling in `notify_worker/home_assistant.rs`;
the guide covers it). Where this design was silent:

- **Reading the feed.** The sender reads each person's feed (`Hub::feed`, so loop protection
  applies) every 5 seconds, the worker's tick, shortened from 30 seconds to match the Telegram bot.
  The position lives in the outbox's producer state; the first read starts at the hub's end, as the
  bot and hub webhooks do. A person is read only when they route a hub kind and are declared in
  `[hub.humans]`. Only a sender holding the hub store reads (`[hub.remote]` is not followed; the
  remote client has no feed): doctor's `notify-sender-without-hub` reports a sender without one. The
  other half of the §3.2 check, a sender that is not the hub host, is not reported: with a PicoMQ
  store every device holds the hub.
- **Kinds.** An ask the person may answer now is `ask`; a post with `for_you` (addressed to them or a
  role they hold, or a thread they posted in) `message`; any other post and changes to subscribed
  paths `watch`. Levels as §3.1, with post priority on top: an urgent message or watched post is
  `alert`, a high watched post `notify`. The person's own settled asks make no record. Records of one
  hub thread form one mail thread.
- **The caller.** The feed is read, and presses act, as the person through `via = home_assistant`,
  bounded by the vault registration's permission profile and the person's own
  (`[hub.humans.<name>] profile`), the pair the Telegram bot uses with the bot user's profile in
  place of the registration's. Reading as `home_assistant` makes a permission ask an `ask` whichever
  channel carries it.
- **Actions.** An ask offers its buttons (the hub's `buttons`, so a permission ask Allow and Deny)
  and Reply where it takes text (`question`, a decision's "other"); Home Assistant shows the first
  three. A message offers Reply, Mute thread, Mute sender; a watched post the mutes. Allow is checked
  against `allow_permission` again at the press, so turning the opt-in off disarms Allow buttons
  already sent. Reply posts the typed text as the person (an ask's text answer, or a reply to the
  post). A press on a post settles its record; a mute's outcome is shown on the phone, since nothing
  else shows it took.
- **Mutes** are the bot's rules: an ask the person may answer, an urgent post and a question in a
  thread addressed to them pass any mute; a thread or a sender, 7 days, per person and vault, in
  the sender's outbox. `vulcan notify status` lists them and `vulcan notify unmute` ends them.
- **Settlement.** Each read also checks the person's open ask records against the hub
  (`ask_detail`): an ask no longer pending or no longer answerable by them (answered, expired,
  withdrawn, forwarded, or gone from sight) settles its records, which clears them on Home
  Assistant. The person's own answer settles them at once, even inside its 5-second retract window
  (taking it back does not bring the notification back); someone else's answer to a role's ask
  once the window has passed. A press that answers settles at once. Telegram cards
  shrink as before, since the bot reads the hub too.
- **Vias.** `via_of` knows `email` and `home_assistant`; `PERMISSION_VIAS` and `APPROVING_VIAS`
  gain `home_assistant` only, since mail carries Open alone (§5.4). The transition schema lists both.
- **Migration.** A person's routed hub kinds are skipped by the Telegram bot for them (by person,
  not vault-wide as for reminders, since the bot maps a Telegram user to one person). Hub webhooks
  are unchanged.

### 11.4 Slice 4 notes

Slice 4 landed on 2026-12-30 (code in `vulcan-app/src/notify/ingress.rs` and `health.rs`,
`vulcan-daemon/src/notify_ingress.rs`, the `notify` scope in `vulcan-daemon/src/api_tokens.rs`, and
`/health` and `/metrics` in `vulcan-daemon/src/rest.rs`; the guide covers it). Where this design was
silent:

- **Tokens.** A `notify` token is a vault API token (`vulcan vault token create --notify --person
  <name> --label <source> [--may-alert] [--per-hour <n>]`), not an MCP connection token, since the
  design names a vault token. The label is required: it is the source. The person must be declared
  when the token is made and again when a request arrives (409 otherwise). Every REST route refuses a
  notify token; the ingress refuses every other credential and a token of another vault.
- **Listener.** The ingress records into the outbox of the device the listener runs on, reading the
  registry and token store from its device state, so it works in the daemon and in a listener run on
  its own; that device sends only if its `daemon.toml` has the channels. The vault must be one the
  listener serves.
- **Formats.** Vulcan's format rejects unknown fields (so a sender cannot ask for a kind, a target or
  actions) and the `feed` level. Without `dedupe` every request is its own record. Alertmanager
  alerts are keyed by fingerprint (else a hash of the labels) and deduped per start, so a repeat
  is a duplicate and a re-fire after resolution is new; the `severity` label sets the level. At most
  100 alerts and 256 KiB per request; bodies are cut at 16 KiB.
- **Labelling.** The kind's label stays `External`; the subject is `<source>: <subject>` and the
  body ends in `External (<source>)`, since the record has no source field and the renderers show
  the subject everywhere.
- **Rate limit.** Counted from the outbox (records of the token made in the last hour), so it holds
  across restarts and listeners; resolutions, duplicates and unrouted requests are not counted. A
  request whose notifications were all refused gets 429 with `Retry-After: 600`.
- **Monitoring.** `/health` gains `notify`; failure messages only for the companion credential, since
  a vault token may sit on another device. Because Prometheus cannot send the protocol header,
  `GET /metrics` exposes the same as gauges with a bearer credential but no protocol header; it is
  on the same loopback listener. The names are in the guide (`vulcan_notify_outbox_*`,
  `vulcan_notify_channel_*`, `vulcan_daemon_up`, `vulcan_daemon_vault_healthy`).

## 12. Decisions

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
- **2026-12-28, Eric:** after two review rounds, superseding parts of the entry above: the Home
  Assistant return path stays the websocket, with an admin HA token on Citadel accepted; email
  carries only an Open link at first, with confirm pages and replies by mail a later slice; the
  generic webhook channel is deferred; the conversational Telegram bot stays without
  notifications; migration runs beside the old paths, kind by kind; the review changes (two
  channels, sending device per producer, lighter policy, per-channel detail, ingress on the MCP
  listener with a `notify` token scope) and the gaps in §2 are accepted.
