# Notifications

Vulcan sends notifications for people through one pipeline: producers write a notification record to
a device-local outbox, a router picks channels from the person's routes and applies their quiet hours,
and each channel sends what is due. The design is [`docs/design/notifications.md`](../design/notifications.md).

This release has the first slice: the **email** channel (sending only, each mail carrying one Open
link into the web app) and four kinds of notification:

| Kind | What | Level |
|---|---|---|
| `sync` | sync notices: failed, conflicted, paused, still open (daily), fixed | `notify`; a paused branch or a shared device identity `alert`; a fix `silent` |
| `route` | integration route runs that failed, were interrupted or finished with conflicts | `notify` |
| `validation` | notes that newly fail their mdbase schema, each problem told once | `notify` |
| `digest` | the vault's agenda for the day, once a day | `silent` |

Home Assistant, the hub kinds (`ask`, `message`, `watch`), reminders and the ingress for other
services (`external`) come in later slices. Until then the Telegram bot, the alert ledger's desktop,
webhook, ntfy and command sinks, and hub webhooks keep working as before.

## Who receives what: the vault config

What is routed where lives in the shared vault config (`.vulcan/config.toml`), so every device
agrees on it:

```toml
[notifications]
sender = "citadel"                      # device ID (`vulcan device show`) or VULCAN_RUNNER name

[notifications.people.eric]
email = "eric@example.org"
time_zone = "Europe/Berlin"
quiet_hours = "23:00-07:00"             # local; may wrap midnight
digest_time = "07:00"                   # local; 07:00 when unset
detail = { email = "full" }             # full | title | minimal

[notifications.people.eric.routes]      # kind → channels
sync = ["email"]
route = ["email"]
validation = ["email"]
digest = ["email"]
```

- A kind without a route reaches nobody (later, only the web app).
- `detail`: `full` sends the subject and body, `title` the subject only, `minimal` only the kind and
  vault. Email defaults to `full`.
- Quiet hours make everything but `alert` silent. Email is not affected; Home Assistant will be.
- Routes may already name `home_assistant`; it is skipped until that channel exists.

`vulcan doctor` reports mistakes here: unknown kinds or channels, email routes without an address,
times and time zones that do not parse.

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

Put the variables in `daemon.env` beside `daemon.toml`; the daemon and `vulcan notify` read it.
Restart the daemon after changing `[notifications.email]`.

## Which device sends

- **Sync notices:** every device with `[notifications.email]`, for its own clone, beside the alert
  ledger's other sinks (`vulcan daemon alert-status` lists the `notify` sink).
- **Route results:** the device that ran the route (its `owner_device`, when set).
- **Validation problems and digests:** only the vault's `[notifications] sender`.

A device without `[notifications.email]` sends nothing through the pipeline and keeps its desktop or
Termux notices. While a vault routes `validation` or `digest`, the Telegram bot stops sending that
kind for it.

## Mail

- Subject: `[urgent] ` for `alert`, `[fyi] ` for `silent`, then `<Kind>: <subject> · <vault>`.
- Headers for filters: `X-Vulcan-Kind`, `X-Vulcan-Level`, `X-Vulcan-Vault`, and
  `List-Id: <kind.vault.vulcan>`.
- Threading: the notices of one sync problem, one route or one vault's validation form one mail
  thread.
- Plain text and HTML. Raw HTML in a body is shown as text, only `https:` and `mailto:` links are
  kept (with their host shown), and nothing is loaded from elsewhere.
- Open links into the web app appear when a named MCP remote serves the vault over https.

## The outbox

The outbox is `daemon/notify.sqlite` in the user state directory. A delivery that fails with a
network problem, a 4xx answer or a timeout is retried, from 30 seconds doubling to an hour; one that
fails with a configuration error (a bad login, an unknown recipient, a missing variable) is not, and
shows in status. A fixed sync problem cancels its notices still unsent; a clean route run does the
same for the route's failures. Bodies are dropped 7 days after delivery and rows after 30 days.

## Commands

```sh
vulcan notify status                     # this device's role, the channel, pending and failed deliveries
vulcan notify status --probe             # also log in to the SMTP server
vulcan notify test --person eric --dry-run
vulcan notify test --person eric --kind validation
```

`notify test` sends one sample right away, not through the outbox, and records the channel's health.
