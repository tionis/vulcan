# Notifications over email and Home Assistant

Status: design in progress, 2026-12-28, worked out with Eric step by step. Nothing here is
implemented. Brief: Grimoire task `vulcan-email-notifications-design` (parent
`notifications-to-email`). Eric decided on 2026-12-27 to move every notification that reaches him
on Telegram onto his own infrastructure, email and Home Assistant, and to retire Telegram for
them.

Sections still marked *open* are decided in later steps of the session; §10 records each decision.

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

## 3. The pipeline and the channel boundary

*Open (step 2).*

## 4. Routing and configuration

*Open (step 2).*

## 5. Interactivity

*Open.*

## 6. Email channel

*Open.*

## 7. Home Assistant channel

*Open.*

## 8. Migration off Telegram

*Open (step 3).*

## 9. Infrastructure requirements

*Open (step 3).*

## 10. Decisions

- **2026-12-27, Eric:** full migration of owner notifications off Telegram onto his own
  infrastructure, email and Home Assistant (from the brief).
- **2026-12-28, Eric:** the inventory in §1 is complete.
- **2026-12-28, Eric:** scope as in §2: items 1–6 in the design, escalation and a cross-source
  digest as follow-on slices, a history page and the chat bot's conversational features out. The
  delivery-policy part of hub-attention S4 goes ahead despite the S4 hold.
