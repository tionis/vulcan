# Central sync notifications: every checkout reports to one place

Status: accepted (Eric, 2027-01-02, §10) after two adversarial reviews; slice 1 built (branch
`task/vulcan-ntf6-slice1`, awaiting review). It extends
[`notifications.md`](notifications.md) (the pipeline, slices 1–4) and
[`../specs/git-sync/sync-notices.md`](../specs/git-sync/sync-notices.md) (what a sync notice is).
Task: Grimoire `wiki/Tasks/central-vault-notifications.md`.

Eric, 2027-01-01: "Long term I'd like to have some centralized notification system for all wiki
checkouts".

## 1. The problem

Each device produces sync notices for its own clones (`notifications.md` §3.2). Only a device with
email or Home Assistant credentials in `daemon.toml` can send them beyond its own desktop, and in
practice that is Citadel alone. enterprise, normandy and mako show desktop notices that are missed
when Eric is not at that machine, and nobody notices a laptop that has stopped syncing: a device
that is off, asleep or broken sends nothing.

Mail or Home Assistant credentials on every device would fix the first half and is what the task
rules out: a mail password on every laptop, and still no view of the whole.

## 2. Goals and non-goals

Goals:

1. A sync notice from any daemon-running device reaches Eric through the routes Citadel already
   has (email, Home Assistant, digest), naming the device and wiki.
2. One view of every checkout's sync health on Citadel: `vulcan notify devices` (a web app page
   later).
3. A device not heard from for longer than its usual absence is reported once, cleared when it is
   heard again, and a Citadel or proxy outage does not make every device look silent.
4. A device holds one revocable, narrow credential, and nothing that can read a vault, send mail
   or act in the house.

Non-goals:

- Replacing desktop and Termux notices. They stay.
- Forwarding other kinds. Hub, reminder, digest, validation and route kinds are produced on the
  sender or route owner, which is Citadel already.
- Termux devices. Their `vulcan sync run` jobs have no ledger and no daemon (`sync-notices.md`
  §10), so they neither forward nor heartbeat; `vulcan notify devices` cannot see them. A later
  slice could send a heartbeat at the end of `vulcan sync run` (§11).
- Remote control of a device. Forwarding is one way.
- Syncthing or geth health.

## 3. Shape

```
enterprise daemon ─┐  sync notices: the existing Webhook sink (ledger, retries, Idempotency-Key)
normandy daemon ───┼──► POST <endpoint>/notify/<collector>   ──► Citadel outbox ─► email / HA / digest
mako daemon ───────┘  heartbeats: a timer, best effort          └─► device state ─► staleness, reconciliation
```

- **Device side: no new sink.** `[notifications.forward]` in `daemon.toml` expands to a `Webhook`
  sink (`registry.rs` `DaemonWebhookNotificationConfig`, JSON format, `token_env`, sync events
  only) plus a heartbeat timer. The Webhook sink already sends the sync notice event with a bearer
  token and `Idempotency-Key: vulcan-sync-notice-<id>`, through the durable ledger
  (`alert_delivery.rs` around 1152–1216).
- **Citadel side: the existing ingress route.** `POST <endpoint>/notify/<vault>` already
  authenticates vault tokens, records into the outbox, rate-limits from the outbox and settles by
  key (`notify_ingress.rs`, `notify/ingress.rs`). A token with the new `forward` scope selects a
  `vulcan-sync` parser there instead of Vulcan's and Alertmanager's formats.
- **New code** is the `forward` scope, the `vulcan-sync` parser, heartbeats with the device state
  they update, staleness, and heartbeat reconciliation. One change to existing behaviour, needed
  anyway: the alert ledger learns to give up (§5.4).

Nothing new is reachable if the collector is a vault the listener already serves (§4).

## 4. The collector vault and the device token

A notice is about a clone of some wiki on some device, and the devices clone several wikis, not
all served by Citadel. Forwarding therefore goes to one **collector vault** on Citadel, whose
`[notifications.people]` and routes decide where records go. The ingress accepts only vaults its
listener serves (`notify_ingress.rs` 118–127), so the collector must be one. Grimoire is, today;
a dedicated vault would have to be added to the public remote (§10, question 1).

A device authenticates with a **device token**, a vault API token of the collector with a new
scope, `forward`:

```
vulcan vault token create grimoire --forward --device enterprise --person eric [--may-alert] [--replace]
```

- **Identity is the device name, never the token id.** Every key (dedupe, settles, device state)
  uses `--device`. A payload's `machine` is display only. `token create --forward` refuses a
  device name that already has a live token unless `--replace`, which revokes the old token in
  the same step. Rotating a device's token therefore keeps its open records, settlements and
  state.
- **`--person`:** the one person the device's records are for, checked as for `notify` tokens
  (declared at creation and per request; 409 otherwise). Citadel's own sync notices go to every
  person who routes `sync`; forwarded ones go to the device's person. One owner per device is the
  common case; a shared device would need several tokens, which the name rule forbids. Left for
  later.
- **`--may-alert`** (default off): without it, forwarded records are capped at `notify`, as for
  `notify` tokens. The level otherwise comes from the payload's `cause`, so a token without the
  cap could alert at will.
- **Rate:** at most 60 records an hour per device, counted from the outbox as ingress does;
  heartbeats are not records and are accepted at most once a minute.
- Per-device settings that may change live in the collector's config, not the token:

  ```toml
  [notifications.devices.mako]
  stale_after = "7d"        # default 3d; "off" disables staleness for the device
  ```

- A `forward` token is refused by every REST route, by MCP, and by the `notify` parsers; a
  `notify` token cannot send the `vulcan-sync` format.

**Rollback hazard.** An older binary rejects a token store containing an unknown scope
(`api_tokens.rs` 380–395), which would stop REST, feeds and the Alertmanager ingress on Citadel.
Two measures: the loader in the same release keeps a token with an unknown scope as an opaque
entry (with a warning), unusable but preserved when the store is rewritten (`mutate`,
`api_tokens.rs` 399–420), so later scopes are safe; and the release notes say to revoke the
forward tokens (a new `vulcan vault token revoke --scope forward`) before downgrading Citadel past
it.

On the device, the token goes into `daemon.env`, and `daemon.toml` names it:

```toml
[notifications.forward]
endpoint = "https://vulcan.example.org"   # Citadel's public MCP/ingress URL
vault = "grimoire"                        # the collector
token_env = "VULCAN_FORWARD_TOKEN"        # from daemon.env
heartbeat_minutes = 15                    # 0 turns heartbeats off
```

Desktop notices keep following the existing `notifications.desktop` setting. `vulcan daemon
plan|apply` handle the section like other notification settings. An older daemon ignores the
section silently (`DaemonNotificationConfig` does not deny unknown fields), so `vulcan doctor` on
Citadel is what shows a device that has a token but never reports (§6.2).

The expanded sink has the reserved id `forward`, not `webhook:<name>`, so it cannot collide with a
user's webhook. Like `Notify`, it is exempt from the wiki's permission profile check
(`authorize_sink`, `alert_delivery.rs` 1067): the destination is fixed by device configuration, not
by vault content, and a vault profile without network access must not silence the device's own
health reports.

**Reach of a stolen device token:** `sync` records about that device for one person, at most
`notify` unless `--may-alert`, 60 an hour, with bodies rendered as plain text (§5.2); it can make
that device look healthy or unhealthy in `vulcan notify devices`. It reads nothing, cannot pose as
another device, and cannot choose a kind, recipient, link or action. `vulcan vault token revoke`
on Citadel ends it.

## 5. Forwarded notices

### 5.1 The request

The Webhook sink's body, unchanged: the sync notice event, version 1 (`alerts.rs`), with
`event`, `wiki_id` and, for grouped notices, `wikis`, `notice_id`, `class`, `cause`, `machine`,
`opened_unix_seconds`, `failing_cycles`, `duration_seconds`, `reminder`, and the rendered `title`
and `body` (`RemoteAlertPayload`, `alert_delivery.rs` 22–27).
Citadel reads the fields it needs and ignores the rest, so new optional event fields need no
change there. Bounds: 64 KiB per request; wiki ids at most 100 characters each, at most 50 in a
group; title cut at 120 characters, body at 16 KiB.

### 5.2 The record on Citadel

| Record field | From |
|---|---|
| `vault` (outbox column) | the collector: mail threading, List-Id and links are the collector's |
| `kind` | `sync` |
| `dedupe` | `forward:<device>:<notice_id>` |
| `settles` | `forward:<device>:<problem id>` (the notice id before its last `:`) |
| `level` | `alert` only with `--may-alert` and `cause` `branch-paused` or `shared-identity`, and never for a reminder; `notify` otherwise; `silent` for fixed |
| `subject` | `<wiki> on <device>: <what>`; a grouped notice `<n> wikis on <device>: <what>` |
| `body` | plain text: the notice's body, with the wikis of a group listed, ending `Forwarded from <device>`; marked plain text on the record, so the mail renderer escapes it instead of parsing Markdown (`render.rs` 178–203) and a payload cannot place a link |
| `link`, `actions` | none: a device has no public URL, so Home Assistant shows no button; the Devices page (§7) becomes the link once it exists |

- A fixed notice (`sync_recovered`) settles the problem's records, which clears them on Home
  Assistant, and makes a `silent` record for the digest.
- A reminder (`sync_reminder`) is a new record with its own dedupe.
- **Settled problems** are remembered in a small outbox table, `(device, problem id, settled at)`,
  kept 90 days after settlement. A notice whose problem is in it is dropped (a replay after a
  device restore, a reordered retry). The outbox's own dedupe looks only at unsettled rows and
  prunes by row age, so it cannot do this.
- Citadel's own clones keep going through its `Notify` sink, unchanged.

### 5.3 Records that would never settle

Some device-side events end a problem without a fixed notice: a wiki removed or renamed on the
device drops its problems silently (`problems.rs` 511–517); a reseeded `problems.json` gives open
problems new ids. Heartbeats close the gap (§6.1). Each lists the keys of the device's open,
notified problems: each problem's own id (its reminders use it) and the problem part of its
`notified` notice id, so the members of a group all report the group's key while any of them is
open. Citadel settles an open forwarded
record of that device only when its key is missing from **two consecutive heartbeats** and the
record was created before the first of them was received. A heartbeat snapshot taken just before an
opening was delivered therefore never closes it. Reconciled problems make no "fixed" record and are
not added to the settled-problems table, so a later notice for the same problem still comes
through.

**Grouped notices** open under their first member's id while each member's fix carries its own.
Settling a group under every member id would close it at the first member's fix while the others
still fail. Instead (vulcan-grimoire's review, 2027-01-02) a fixed notice carries `closes`: the
problem keys no problem left open on the device is known under, its own and its opening's, so a
group's key is closed only by its last member's fix. The collector settles, and remembers as
settled, exactly those keys (the notice's own key when the field is absent, nothing when it is
empty), and Citadel's own producer settles the same list.

### 5.4 The device side

- The Webhook sink today maps every non-2xx to one `http_status` failure
  (`alert_delivery.rs` 1211–1215). It is changed to return the status class and `Retry-After`, which
  the rules below need.
- 2xx is delivered; the ingress already answers a duplicate with 200 and a `duplicates` count
  (`notify/ingress.rs` 371–376).
- Network errors, 5xx, 408, 425 and 429 (honouring `Retry-After`) are retried with the ledger's
  backoff.
- Every other 4xx (400, 401, 403, 404, 409 for an unknown person, 410, 413, 422, …) is a
  configuration error: not retried (vulcan-grimoire's review, 2027-01-02).
- 1xx and unfollowed 3xx keep the backoff until the 7-day limit.
- **The ledger learns to give up**, for every sink, not only forwarding. Today `mark_failed`
  always reschedules (`alert_delivery.rs` 1626–1641), and once 512 records wait the ledger refuses
  new ones (1861–1870), stopping the desktop and every other sink. A target is now **abandoned**
  after a configuration error or 7 days of retries. An abandoned target counts as done for
  trimming. It is shown in `vulcan daemon alert-status` and reported by doctor, and is never
  sent a "fixed" notice (`settle_owed` counts only delivered targets). After a device has been
  offline more than 7 days, Citadel learns of a problem still open only from its next daily
  reminder, and from the heartbeat's `state` at once.
- A problem opened and fixed while the device was offline never reaches Citadel: the ledger
  retires undelivered openings when the problem resolves (`alert_delivery.rs` 1427). That is
  intended; it shows in the next heartbeat's history only as a later success.

## 6. Heartbeats and staleness

### 6.1 The heartbeat

Every `heartbeat_minutes` (default 15), at daemon start, and when the wall clock jumps ahead of
the monotonic clock by more than two intervals (a resume from sleep; the daemon has no sleep
event of its own), the device posts to the same route:

```json
{
  "type": "heartbeat",
  "daemon_version": "0.7.2",
  "heartbeat_minutes": 15,
  "checkouts": [
    { "wiki": "grimoire", "state": "ok", "last_success_unix_seconds": 1798675200,
      "open_problems": ["01MB…"] }
  ]
}
```

- `checkouts`: every wiki the daemon syncs, at most 200. `state` is derived, not invented:

  | `state` | When |
  |---|---|
  | `needs-you` | an open problem of class `needs-you` |
  | `failing` | the latest job failed, or an open `persisting` problem has notified |
  | `paused` | paused by request or held back (battery, metered) |
  | `ok` | otherwise |

- `open_problems`: the keys of open problems that have notified (§5.3).
- `heartbeat_minutes`: the device's interval, which staleness needs (§6.3).
- Heartbeats bypass the ledger: a missed one is missed, and a device back after a day sends one,
  not 96.
- A heartbeat makes no record. It updates the device state, settles what §5.3 says, and settles
  staleness (§6.3).

### 6.2 The device state

Citadel keeps, per device name, in the outbox database (device-local, never in the vault or cache):
last heard on Citadel's own clock (device clocks are never compared), daemon version, and the last
heartbeat's checkouts. Forgetting a device (`vulcan notify devices forget <name>`, offered when its
token is revoked without `--replace`) removes it.

`vulcan notify devices` on Citadel:

```
DEVICE      LAST HEARD       VERSION  CHECKOUTS
citadel     (this device)    0.7.2    grimoire ok, saga ok, mimir ok
enterprise  4 minutes ago    0.7.2    grimoire ok, saga failing
mako        2 days ago       0.7.1    grimoire ok                       stale after 7d
normandy    11 minutes ago   0.7.2    grimoire paused
```

Citadel's own checkouts come from its own state, so every daemon-run checkout is covered.
`--output json` gives the same for scripts and the web app. Doctor on Citadel warns about a device
token that has never sent a heartbeat 2 days after it was made.

### 6.3 Staleness

Only heartbeats count as hearing from a device: a forwarded notice does not refresh its "last
heard" (vulcan-grimoire's review, 2027-01-02).

- A device is **stale** when `now − last heard − downtime > stale_after + 2 × heartbeat_minutes`.
  `downtime` is the time since last heard during which Citadel's listener was not running: the
  listener writes an "alive" mark to the outbox database every minute, and a gap between marks
  longer than two minutes counts as downtime. A daily restart for a self-update adds a minute or
  two; a four-day outage adds four days. Nothing resets on restart.
- **Nobody reporting:** when no device at all has been heard for more than 24 hours (or four of the
  longest heartbeat intervals, if longer) while the listener ran, Citadel makes one record, "No
  device has reported for <duration>: check the ingress and its proxy", and makes no per-device
  staleness records while it holds. 24 hours, not an hour, because a night with every laptop
  asleep is no outage, and each silence counts as downtime that delays real staleness
  (vulcan-grimoire's review, 2027-01-02). It settles when any device is heard; per-device
  staleness then resumes with the time of the silence counted as downtime. This needs at least two
  devices with heartbeats whose staleness is on; a device with `stale_after = "off"` takes no
  part.
- Otherwise going stale makes one `sync` record, `<device> has not reported for <duration>`,
  level `notify`, settles key `forward:<device>:stale`. Hearing from the device settles it with a
  `silent` "reporting again" record.
- A stale device is reminded weekly, not daily: a laptop in a drawer is not news every day. This
  is new behaviour for the pipeline, where reminders are the producer's business (sync problems
  remind daily); the staleness producer owns its own cadence.
- A device never heard from is not stale; `vulcan notify devices` shows it as `never`.

A checkout that reports but has not synced for long is the device's own sync notices' business; the
heartbeat's `last_success_unix_seconds` is shown, not judged again.

## 7. Web app (later)

A Devices page reading the same state (`GET <endpoint>/api/notify/devices`, owner only). The CLI view
answers "one view" until then.

## 8. Alternatives considered

- **Mail or Home Assistant credentials on every device.** Ruled out by the task: secrets on every
  laptop, no view of the whole, no staleness.
- **A new sink and route** (this draft's first version). The Webhook sink and the ingress route
  already do delivery, retries, dedupe, settlement and rate limits; a scope choosing a parser keeps
  `forward` and `notify` apart without a second code path.
- **Devices post to the agent hub.** Needs a posting hub grant per device; the hub has no
  settlement for fixed problems or staleness, and it is for agents and people, not machine health.
- **Citadel polls the devices.** Laptops are behind NAT and asleep; polling needs a listener on
  every device.
- **Devices commit a status file to a repository.** Health reported through the thing that fails,
  noisy history, and staleness still needs Citadel.
- **PicoMQ.** Ties notifications to one hub backend and to devices holding that store; HTTPS to
  Citadel works for every device.

## 9. Rollout and infrastructure (for Gandalf)

1. A Vulcan release with slice 1 (§11).
2. On Citadel: upgrade, then for each of enterprise, normandy and mako
   `vulcan vault token create grimoire --forward --device <name> --person eric --may-alert` (Eric
   approves each new token). `sync` routes in `[notifications.people.eric.routes]` as for Citadel's
   own sync notices (§10).
3. On each device: upgrade first, then the token into `daemon.env`, `[notifications.forward]` into
   `daemon.toml` (through `vulcan daemon apply` where the manifest is managed), restart, and
   `vulcan notify forward test`, which sends a heartbeat and a test notice that Citadel records as
   `silent`.
4. Monitoring: Citadel's `/health` and `/metrics` already cover the outbox; slice 1 adds
   `vulcan_notify_devices_stale` and `vulcan_notify_devices_last_heard_seconds`.
5. Rollback of Citadel below the release: revoke `forward` tokens first (§4), then let the
   outbox drain (`vulcan notify status` shows nothing pending) before installing the older
   binary. The outbox's `plain` column is added without a version bump, so an older binary
   still reads it, but it would render a waiting forwarded record's body as Markdown.

No new host, port, proxy rule or public endpoint while the collector is Grimoire.

## 10. Decisions

**Eric, 2027-01-02**, on the four open questions of the reviewed draft:

1. **Collector vault:** Grimoire. It is already served, so nothing new becomes reachable.
2. **Staleness:** 3 days for every device by default, reminded weekly. Per-device limits go in
   `[notifications.devices.<name>]` when wanted.
3. **Routing:** forwarded notices route like Citadel's own sync notices. Device tokens are made
   with `--may-alert`, so branch pauses and identity failures may alert, and fixed notices reach
   only the digest.
4. **Desktop notices:** the forwarding devices keep them.

## 11. Slices

1. **Device side:**
   - status classes and `Retry-After` from the Webhook sink, and the ledger's abandoned state;
   - `[notifications.forward]` expanding to the `forward` sink, exempt from profile checks;
   - heartbeats, and `vulcan notify forward test`.

   **Citadel side:**
   - the `forward` scope, `token create --forward` and `--replace`, `token revoke --scope`;
   - tolerance of unknown scopes, preserved on rewrite;
   - plain-text records in the mail renderer;
   - the listener's alive marks;
   - the `vulcan-sync` parser;
   - the settled-problems table, device state, reconciliation and staleness;
   - `[notifications.devices]`;
   - `vulcan notify devices`, doctor checks on both sides, and the metrics.

   **Also:** the fix for grouped notices in Citadel's own producer, the guide, and the
   `sync-workflow` and `diagnostics-and-repair` skills.
2. The web app Devices page.
3. Only if wanted: a heartbeat from `vulcan sync run` on Termux; forwarded route results; several
   people per device.

## 12. Tests

- **Replay:** the same notice twice is one record; a notice for a settled problem is dropped,
  including after 30 days.
- **Rotation:** `--replace` keeps open records, and a fix after rotation settles the old record.
- **Reconciliation:**
  - a wiki removed on the device, a reseeded `problems.json`, and a group whose last member is fixed
    all settle after two heartbeats;
  - a group with one member still open stays open;
  - a heartbeat racing an opening does not settle it;
  - a reconciled problem's later reminder still comes through.
- **Staleness:**
  - daily restarts do not postpone staleness, and a long outage is counted as downtime;
  - a proxy outage makes one "nobody reporting" record and no per-device records;
  - a never-heard device is not stale;
  - reminders are weekly.
- **Device responses:** a vault profile without network access does not block the `forward`
  sink; 409 and 401 are not retried and end as abandoned; 429 honours
  `Retry-After`; a full ledger of abandoned targets accepts new records.
- **Token reach:** a `forward` token is refused by REST, MCP and the `notify` parsers; payload
  identity is ignored; bodies render as plain text; no alert without `--may-alert`; reminders
  never alert.
- **Rollback:** a token store with an unknown scope loads with a warning and keeps the token
  through a rewrite.
