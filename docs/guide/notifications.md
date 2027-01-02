# Notifications

Vulcan sends notifications for people through one pipeline: producers write a notification record to
a device-local outbox, a router picks channels from the person's routes and applies their quiet hours,
and each channel sends what is due. The design is [`docs/design/notifications.md`](../design/notifications.md).

This release has two channels: **email** (sending only, each mail carrying one Open link into the
web app) and **Home Assistant** (companion-app push with buttons whose presses come back over HA's
websocket API), and nine kinds of notification:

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
| `external` | other services through the [ingress](#ingress-for-other-services), such as Alertmanager or n8n, with Open and Acknowledge | as sent, at most `notify` unless the token may alert |

The Telegram bot, the alert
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

## Ingress for other services

Other services send notifications to `POST <endpoint>/notify/<vault>` on the MCP HTTP listener (the
one behind your HTTPS proxy; the daemon's REST API stays loopback only), where `<vault>` is the
registered vault ID. Each service gets its own `notify` token, which names the person its
notifications go to:

```sh
vulcan vault token create grimoire --notify --person eric --label alertmanager
vulcan vault token create grimoire --notify --person eric --label n8n --may-alert --per-hour 60
```

The label is the source the notifications are shown with (`alertmanager: Disk almost full`, and
`External (alertmanager)` under the body). The person must be declared in `[notifications.people]`
and route `external` to a channel; a notification they route nowhere is not kept. A notify token
works only on this endpoint, sent as `Authorization: Bearer <token>`; every REST route refuses it,
and the endpoint refuses every other credential. Revoke it with `vulcan vault token revoke`.

The body is JSON, at most 256 KiB, in one of two formats:

```json
{ "subject": "Backup failed", "body": "Markdown…", "level": "notify",
  "link": "https://…", "dedupe": "backup-nightly" }
```

`subject` is required; `level` is `alert`, `notify` (the default) or `silent`; `link` must be https.
While a notification with a `dedupe` key is open, the same key again is a duplicate;
`{"dedupe": "backup-nightly", "resolved": true}` settles it, which clears it on Home Assistant and
stops a mail not yet sent. Without `dedupe` every request is a notification of its own.

**Alertmanager's** webhook JSON is taken as it is, so no bridge is needed:

```yaml
receivers:
  - name: vulcan
    webhook_configs:
      - url: https://vulcan.example.org/mcp/notify/grimoire
        send_resolved: true
        http_config:
          authorization:
            credentials_file: /etc/alertmanager/vulcan-notify-token
```

Each alert is one notification, keyed by its fingerprint and start: a repeat of a firing alert is a
duplicate, and its resolution settles it. The subject is the `summary` annotation (else the
`alertname` label), the body the `description` annotation and the labels, the link the
`generatorURL` when it is https. The level comes from the `severity` label: `critical`, `page` or
`emergency` alert, `info`, `none` or `low` silent, anything else notify.

An ingress notification never carries hub authority: its kind is always `external`, it answers no
ask, and its only buttons are Open and Acknowledge. Without `--may-alert` it is capped at `notify`,
so it never breaks through quiet hours. A token takes 30 new notifications per rolling hour unless
`--per-hour` says otherwise (resolutions and duplicates do not count); past that it gets 429 with
`Retry-After`. Other answers: 200 with what was done (`recorded` IDs, `duplicates`, `settled`,
`unrouted`, `rate_limited`), 400 for a body it does not take, 401 for a missing or unknown token,
403 for another scope or another vault's token, 404 for a vault this listener does not serve, 409
for a person not declared, 413 and 415.

The notifications are written to the outbox of the device serving the listener, so that device's
`daemon.toml` needs the channels ([How a device sends](#how-a-device-sends-daemontoml)).

## Central sync notifications

Each device notices problems with its own clones, but only a device with email or Home Assistant
credentials can send them further, and nobody notices a laptop that stopped syncing. Forwarding
fixes both: every daemon-running device sends its sync notices and a heartbeat to one **collector
vault** served by the device that has the channels, whose `[notifications]` route them like its
own sync notices. The design is
[`docs/design/central-sync-notifications.md`](../design/central-sync-notifications.md).

On the collector, make one device token per device:

```sh
vulcan vault token create grimoire --forward --device mako --person eric --may-alert
vulcan vault token create grimoire --forward --device mako --person eric --may-alert --replace  # rotate
```

The device name is the device's identity in every record, so a rotated token (`--replace` revokes
the old one in the same step) keeps its open notices and state. A name holds live tokens in one
collector vault only. The person must be in
`[notifications.people]` and route `sync`. Without `--may-alert` forwarded notices are capped at
`notify`; with it, branch pauses and shared identities may alert, as Citadel's own do. A device
takes 60 records an hour. A forward token works only on the ingress and only for this format: REST,
MCP and `notify` payloads refuse it. It reads nothing and cannot pose as another device.

On each device, put the token in `daemon.env` and name it in `daemon.toml` (directly or through
`vulcan daemon apply`), then restart the daemon:

```toml
[notifications.forward]
endpoint = "https://vulcan.example.org"   # the collector's public MCP/ingress URL
vault = "grimoire"                        # the collector vault
token_env = "VULCAN_FORWARD_TOKEN"        # from daemon.env
heartbeat_minutes = 15                    # 0 turns heartbeats off
```

`vulcan notify forward test` sends a heartbeat and a test notice, which the collector records as a
silent notification for the digest, and explains a refusal. The section adds a sink named
`forward` to the alert ledger, so notices keep its retries and deduplication and show in `vulcan
daemon alert-status`; no vault's permission profile gates it. A revoked token or an unknown person
is a configuration error: the ledger gives up at once instead of retrying, as it does after a week
of failures, and `vulcan doctor` reports it. Desktop notices stay as they are.

On the collector a forwarded notice reads `<wiki> on <device>: <what>`, its body as plain text
(links are not linked), ending `Forwarded from <device>`, without an Open link or buttons. A fixed
notice settles the problem's notifications and is a silent one itself; a replayed notice for a
settled problem is dropped for 90 days.

**Heartbeats** go at daemon start, every `heartbeat_minutes`, and after the machine wakes from
sleep. Each lists every checkout the daemon syncs with its state (`needs-you`, `failing`,
`paused`, `ok`), its last success, and its open problems. A problem the device no longer reports in
two heartbeats in a row settles on the collector (a wiki removed on the device, say), without a
fixed notice.

Only heartbeats count as hearing from a device; a forwarded notice does not refresh its "last
heard". A device not heard for longer than its limit plus two heartbeat intervals is reported once
(`mako has not reported for 3 days`), reminded weekly, and its next heartbeat settles it with a
silent "reporting again". The limit is 3 days; set another per device in the collector vault:

```toml
[notifications.devices.mako]
stale_after = "7d"    # or "12h", "90m", "off"
```

Time the collector's listener was down (it marks itself alive every minute) does not count. When no
device at all has been heard for more than 24 hours while the listener ran (so not on a night when
every laptop sleeps), one notification says "No device has reported for …: check the ingress and its
proxy" instead of one per device, and the silence does not count against them afterwards. Devices
with `stale_after = "off"` take no part in it.

`vulcan notify devices` on the collector shows every checkout's health; `--output json` gives the
same for scripts:

```
DEVICE      LAST HEARD  VERSION  CHECKOUTS
citadel     (this device)  0.7.2  grimoire ok, saga ok
enterprise  4m ago      0.7.2    grimoire ok, saga failing
mako        2d ago      0.7.1    grimoire ok                  stale after 7d
normandy    never       -        -                            token made 3d ago
```

`vulcan notify devices forget <name>` removes a device's state after its token is revoked for good.
Before downgrading the collector past the release that added forwarding, revoke the device tokens
with `vulcan vault token revoke --scope forward` (this release keeps tokens of scopes it does not
know, but older ones refuse the whole token store), then let the outbox drain: wait until `vulcan
notify status` shows nothing pending, so the older binary never sends a waiting forwarded
notification, whose body it would read as Markdown.

## Monitoring the outbox

The daemon's `GET /health` (on the loopback REST API, with an API token or the companion credential)
reports this device's outbox under `notify`:

```json
"notify": {
  "present": true, "pending": 0, "failed": 0, "oldest_pending_age_seconds": 0,
  "channels": [ { "channel": "email", "last_success_ms": 1767088800000, "failing": false } ],
  "devices_stale": 0,
  "devices": [ { "device": "mako", "last_heard_seconds": 240, "stale": false } ]
}
```

`pending` counts deliveries waiting to be sent, retries included; `oldest_pending_ms` and
`oldest_pending_age_seconds` say how long the oldest has waited (0 when none waits); `failed` counts
deliveries given up on. Each channel has `last_success_ms`, `last_error_ms`, and `failing` (its last
attempt failed); `last_error`, the message, only for the companion credential.

`GET /metrics` reports the same as Prometheus gauges. It needs a bearer token (a `read` token is
enough) but not the `Vulcan-Protocol-Version` header, so Prometheus can scrape it from the same
host:

| Metric | Labels | Meaning |
|---|---|---|
| `vulcan_daemon_up` | | 1 while the daemon answers; a failed scrape (`up == 0`) means it is down |
| `vulcan_daemon_vault_healthy` | `vault` | 1 when the vault is served with a healthy cache and watcher |
| `vulcan_notify_outbox_present` | | 1 when this device has an outbox |
| `vulcan_notify_outbox_pending` | | deliveries waiting, retries included |
| `vulcan_notify_outbox_failed` | | deliveries given up on |
| `vulcan_notify_outbox_oldest_pending_age_seconds` | | age of the oldest waiting delivery; 0 when none |
| `vulcan_notify_channel_last_success_timestamp_seconds` | `channel` | Unix time of the channel's last delivery |
| `vulcan_notify_channel_last_error_timestamp_seconds` | `channel` | Unix time of its last failure |
| `vulcan_notify_channel_failing` | `channel` | 1 when its last attempt failed |
| `vulcan_notify_devices_stale` | | forwarding devices reported stale and not heard since |
| `vulcan_notify_devices_last_heard_seconds` | `device` | seconds since each forwarding device's last heartbeat |

```yaml
scrape_configs:
  - job_name: vulcan
    static_configs: [{ targets: ["127.0.0.1:3210"] }]
    authorization: { credentials_file: /etc/prometheus/vulcan-read-token }

groups:
  - name: vulcan-notify
    rules:
      - alert: VulcanNotifyDaemonDown
        expr: up{job="vulcan"} == 0 or absent(up{job="vulcan"})
        for: 5m
      - alert: VulcanNotifyOutboxStale
        expr: vulcan_notify_outbox_oldest_pending_age_seconds > 900
        for: 5m
      - alert: VulcanNotifyChannelFailing
        expr: vulcan_notify_channel_failing == 1
        for: 15m
```

Send these alerts through a receiver that does not depend on Vulcan (Alertmanager's own email, for
example). The REST listener's address is in `vulcan daemon config show`; `/health` and `/metrics` stay
loopback only, so the scraper runs on the sending host.

## Commands

```sh
vulcan notify status                     # this device's role, the channels, the HA websocket, mutes, the outbox
vulcan notify status --probe             # also log in to SMTP and check the HA token and services
vulcan notify test --person eric --dry-run
vulcan notify test --person eric --kind validation
vulcan notify test --person eric --channel home_assistant --kind reminder
vulcan notify unmute --person eric --thread 01J… --dry-run
vulcan notify unmute --person eric --all
vulcan notify devices                    # on a collector: every checkout's health
vulcan notify devices forget mako
vulcan notify forward test               # on a forwarding device
```

`notify test` sends one sample right away, not through the outbox, and records the channel's health.
A Home Assistant sample carries sample buttons for its kind that answer only themselves (the phone
shows "Test press received"); they need the daemon running with its websocket up, and `notify
status` then shows the last press.
