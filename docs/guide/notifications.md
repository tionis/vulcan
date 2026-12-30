# Notifications

Vulcan sends notifications for people through one pipeline: producers write a notification record to
a device-local outbox, a router picks channels from the person's routes and applies their quiet hours,
and each channel sends what is due. The design is [`docs/design/notifications.md`](../design/notifications.md).

This release has two channels: **email** (sending only, each mail carrying one Open link into the
web app) and **Home Assistant** (companion-app push with buttons whose presses come back over HA's
websocket API), and eight kinds of notification:

| Kind | What | Level |
|---|---|---|
| `sync` | sync notices: failed, conflicted, paused, still open (daily), fixed | `notify`; a paused branch or a shared device identity `alert`; a fix `silent` |
| `route` | integration route runs that failed, were interrupted or finished with conflicts | `notify` |
| `validation` | notes that newly fail their mdbase schema, each problem told once | `notify` |
| `digest` | the vault's agenda for the day, once a day | `silent` |
| `reminder` | task, calendar and birthday reminders, with Done, Snooze and Later | `notify` |
| `ask` | hub asks the person may answer, with a button per answer | `notify`; urgent `alert`; an `ack` `silent` |
| `message` | hub posts for the person: in a thread addressed to them or a role they hold, or one they posted in | `notify`; urgent `alert` |
| `watch` | other hub posts they read (subscribed threads and topics) and changes to subscribed paths | `silent`; high `notify`; urgent `alert` |

The ingress for other services (`external`) comes in a later slice. The Telegram bot, the alert
ledger's desktop, webhook, ntfy and command sinks, and hub webhooks keep working as before for
whatever is not routed here.

## Who receives what: the vault config

What is routed where lives in the shared vault config (`.vulcan/config.toml`), so every device
agrees on it:

```toml
[notifications]
sender = "citadel"                      # device ID (`vulcan device show`) or VULCAN_RUNNER name

[notifications.people.eric]
email = "eric@example.org"
home_assistant = ["mobile_app_pixel"]   # HA notify services (without `notify.`)
home_assistant_users = ["8f2c…"]        # HA user IDs whose presses count
time_zone = "Europe/Berlin"
quiet_hours = "23:00-07:00"             # local; may wrap midnight
digest_time = "07:00"                   # local; 07:00 when unset
detail = { email = "full", home_assistant = "title" }   # full | title | minimal

[notifications.people.eric.routes]      # kind → channels
sync = ["email"]
route = ["email"]
validation = ["email"]
digest = ["email"]
reminder = ["home_assistant"]
ask = ["home_assistant", "email"]
message = ["home_assistant"]
watch = ["email"]
```

- A kind without a route reaches nobody (later, only the web app).
- `detail`: `full` sends the subject and body, `title` the subject only, `minimal` only the kind and
  vault. Email defaults to `full`; Home Assistant to `title`, because a push leaves the house
  through Firebase or Apple.
- Quiet hours make everything but `alert` silent: Home Assistant sends it on the quiet channel,
  email is not affected.
- `home_assistant_users` are the IDs of the HA users whose phones may answer (HA: Settings →
  People → Users, with advanced mode on). A press by anyone else, an automation or an API client is
  ignored.

`vulcan doctor` reports mistakes here: unknown kinds or channels, routes to a channel the person has
no address or service for, Home Assistant routes without `home_assistant_users`, times and time
zones that do not parse.

## How a device sends: daemon.toml

Each sending device reaches its channels with settings in its own `daemon.toml`, never in the vault:

```toml
[notifications.email]
host = "mail.example.org"
port = 465                              # implicit TLS (default); 587 uses STARTTLS
username_env = "VULCAN_SMTP_USER"       # or username = "vulcan"
password_env = "VULCAN_SMTP_PASSWORD"   # the password comes from the environment only
from = "Vulcan <vulcan@notify.example.org>"
# security = "tls" | "starttls" | "none" (none: loopback hosts only)
# timeout_seconds = 30
```

```toml
[notifications.home_assistant]
url = "https://ha.example.org"          # https, or http for a loopback host
token_env = "VULCAN_HA_TOKEN"           # the default; an admin long-lived access token
# allow_permission = false              # offer Allow on permission asks (unlocked device only)
# timeout_seconds = 30
```

Put the variables in `daemon.env` beside `daemon.toml`; the daemon and `vulcan notify` read it.
Restart the daemon after changing either section.

The Home Assistant token must belong to an **admin** user: only admins may subscribe to the
`mobile_app_notification_action` event the companion app raises for a button press. A dedicated HA
user is best. Nothing is set up in Home Assistant, and HA needs no route back to the sending device.

## Which device sends

- **Sync notices:** every device with `[notifications.email]`, for its own clone, beside the alert
  ledger's other sinks (`vulcan daemon alert-status` lists the `notify` sink).
- **Route results:** the device that ran the route (its `owner_device`, when set).
- **Validation problems, digests, task reminders and hub notifications:** only the vault's
  `[notifications] sender`. For `ask`, `message` and `watch` the sender must hold the hub store (the
  hub host, or a device sharing it through PicoMQ); a vault whose hub is on another device
  (`[hub.remote]`) gets no hub notifications, and `vulcan doctor` reports
  `notify-sender-without-hub`.
- **Calendar and birthday reminders:** the device that owns their route (`owner_device`). Name the
  route's `recipients` by person (`[integrations.routes.<name>.reminders] recipients = ["eric"]`).

A device with neither `[notifications.email]` nor `[notifications.home_assistant]` sends nothing
through the pipeline and keeps its desktop or Termux notices. While a vault routes `validation`,
`digest` or `reminder`, the Telegram bot stops sending that kind for it; while a person routes
`ask`, `message` or `watch`, the bot stops sending them that kind of hub post.

## Mail

- Subject: `[urgent] ` for `alert`, `[fyi] ` for `silent`, then `<Kind>: <subject> · <vault>`.
- Headers for filters: `X-Vulcan-Kind`, `X-Vulcan-Level`, `X-Vulcan-Vault`, and
  `List-Id: <kind.vault.vulcan>`.
- Threading: the notices of one sync problem, one route, one vault's validation or one hub thread
  form one mail thread.
- A mail has no buttons: an ask by mail is answered through its Open link in the web app, and a
  permission ask is never answered by email.
- Plain text and HTML. Raw HTML in a body is shown as text, only `https:` and `mailto:` links are
  kept (with their host shown), and nothing is loaded from elsewhere.
- Open links into the web app appear when a named MCP remote serves the vault over https.

## Home Assistant

Each notification goes to every notify service of the person, tagged with the record's ID (so a
newer one replaces it and a settled one can be cleared), grouped by vault, opening the web app when
tapped:

- `title` detail: the kind and vault as title, the subject as message; `full`: subject and summary.
- `alert`: high priority on the `vulcan-alert` channel (allow it through Do Not Disturb on the phone
  if you want), time-sensitive on iOS. Silent records and anything in quiet hours: the
  `vulcan-silent` channel with low importance, passive on iOS.
- Buttons: up to three (Android's limit). Reminders get Done and the first two snooze options
  (`[bot.reminders] snooze_options`, by default Snooze 1h and Tomorrow); tapping the notification
  opens the web app, and an Open button is added when there is room. An ask gets a button per answer
  (the first three), and Reply… where it takes a typed answer (a question, a decision's "other").
  A permission ask offers Deny and Open; Allow only with `allow_permission = true`, and then only on
  an unlocked phone (an Allow sent while it was on no longer counts once it is off). A message gets
  Reply…, Mute thread and Mute sender; a watched post Mute thread and Mute sender.
- Each button carries a random token that stands for this person, channel, notification and action,
  and lives until the notification settles (or 30 days). A press counts only from one of the
  person's `home_assistant_users`; the first answer on any channel wins.
- The daemon keeps a websocket open to Home Assistant to hear presses. While it is down,
  notifications carry Open only; those still open are sent again with their buttons once it is back.
- Done completes the task (the instance of a recurring one), a snooze moves it, Later snoozes it to
  a typed time. The notification then disappears from every phone. If the task changed elsewhere in
  the meantime, the phone says so.
- An answer answers the ask on the hub as the person, through `via = home_assistant`, bounded by the
  vault registration's permission profile and the person's own: the hub checks it exactly as it
  checks an answer in the web app, so a button never does more than the person could there. Reply…
  posts the typed text: an ask's answer, or a reply in a message's thread.
- Mute thread and Mute sender hold back that thread's (or sender's) posts for 7 days, on every
  channel of the pipeline. An ask the person may answer, an urgent post and a question addressed to
  them pass any mute. `vulcan notify status` lists mutes and `vulcan notify unmute` ends them.

If Home Assistant does not take a notification within two minutes (it is down, or answers 5xx or
429, the companion push cap), or at once after a configuration error (a refused token, an unknown
service), it also goes by email to a person with an address whose route did not already include
email, marked "Sent by email because Home Assistant was unreachable". This covers Home Assistant
being down, not the phone or the push relay, which is why asks should route to both channels.

## The outbox

The outbox is `daemon/notify.sqlite` in the user state directory. A delivery that fails with a
network problem, a 4xx answer or a timeout is retried, from 30 seconds doubling to an hour; one that
fails with a configuration error (a bad login, an unknown recipient, a missing variable) is not, and
shows in status. A fixed sync problem cancels its notices still unsent; a clean route run does the
same for the route's failures, and a reminder done or moved elsewhere for its reminder. An ask
answered, expired, withdrawn or forwarded anywhere (the web app, Telegram, a phone) settles its
notifications within seconds, so its buttons stop working and no mail goes out for it. What already
reached Home Assistant is cleared from the phones. Bodies are dropped 7 days after delivery and rows
after 30 days. The outbox also holds the button tokens, each person's reminder ledger and mutes,
and where each person's hub feed was last read (the first read starts at the hub's end, not its
history).

## Commands

```sh
vulcan notify status                     # this device's role, the channels, the HA websocket, mutes, the outbox
vulcan notify status --probe             # also log in to SMTP and check the HA token and services
vulcan notify test --person eric --dry-run
vulcan notify test --person eric --kind validation
vulcan notify test --person eric --channel home_assistant --kind reminder
vulcan notify unmute --person eric --thread 01J… --dry-run
vulcan notify unmute --person eric --all
```

`notify test` sends one sample right away, not through the outbox, and records the channel's health.
A Home Assistant sample carries sample buttons for its kind that answer only themselves (the phone
shows "Test press received"); they need the daemon running with its websocket up, and `notify
status` then shows the last press.
