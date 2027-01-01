# Calendars and contacts

Status: design contract for Roadmap 15.11, agreed 2026-11-30 after review and amended
2026-12-08 with Eric's decisions on live refresh, change events, tasks, offline writes and
permissions. The network-free core (15.11.1), read-only sources and the agenda (15.11.2), linking
(15.11.3) and the read-only views (15.11.4) are implemented, apart from the items the roadmap
leaves open. Live refresh and change events (15.11.7), task lists, the JS API and writes
(15.11.5) are not built yet. Publication (15.11.6) is deferred.

## Goal and scope

A vault can be the place where its owner, the agents and the chat bot work with calendars and
contacts. "What's on Thursday?" merges tasks, daily-note events, every calendar and birthdays.
A meeting note links to the event it records, a person note to the contact it describes, and an agent
can create an event on a shared calendar. Phones, other people's calendar apps and Obsidian keep
working against a real CalDAV/CardDAV server, which Vulcan does not replace.

The design is server-neutral. Any CalDAV/CardDAV server (Stalwart, Radicale, Nextcloud, Baïkal,
iCloud, Fastmail) and any HTTPS iCalendar feed is a source. Nothing depends on a particular
server, client or machine.

Out of scope:

- **Being a DAV server.** Vulcan serves no CalDAV/CardDAV. A vault-only user who wants phone access
  runs a DAV server, as everyone else does. (The daemon's read-only `tasks.ics` feed and its
  agenda successor are feeds, not DAV.)
- **Relaying between remote systems.** Vulcan never copies an external feed into a CalDAV
  calendar, or one server into another. Tools such as pimsync do that.
- **CalDAV scheduling (RFC 6638).** Vulcan sends no invitations and processes no replies. It also
  refuses writes that would make a scheduling server send them (see [Writes](#writes)).
- **Two-way merge of one collection** between Markdown notes and a server.
- **Two-way merge of person notes and vCards.** Editing the vCard and publishing person notes cover
  both directions without merging them.

## Principle: exactly one authority per collection

Every collection has exactly one authority. This is the existing route `authority` of design
document §4.2, applied per collection:

- **Remote authority** (`authority = "remote"`). Calendars and address books edited on phones or by
  other people, shared calendars, and subscribed feeds. The server is the source of truth. Vulcan
  reads them as a [reference source](#reference-sources). It changes them only through the
  server's API, with the [write-through](#writes) route action.
- **Local authority** (`authority = "local"`). Data authored in the vault: TaskNotes, daily-note
  events, event notes, person notes. The vault is the source of truth. Vulcan may publish it
  one-way to a feed or a Vulcan-owned collection (15.11.6). That collection is read-only for
  everyone else, enforced by a server ACL where the server has one and otherwise by fail-closed
  drift detection.

Nothing changes authority after creation. In particular, an event is never authored as a note,
published, and then handed over to the server: after the first phone edit the note would still look
authoritative while being stale.

## Reference sources

A reference source is the fifth concept beside the four of design document §4.2: a read-only,
non-materialized remote collection. Its items live only in a derived, device-local replica (the
"derived cache" profile of §4.6). They are queryable through calendar, contact and agenda
surfaces, but are never written into the vault as a side effect of reading. It must keep these
four conditions:

1. **Nothing outbound selects from it.** Push routes, publications, exports and site builds select
   only from vault files. Remote data therefore never moves to another remote system through
   Vulcan.
2. **Nothing canonical depends on its identity.** A note refers to an item only through a 15.2
   `reference` binding that names the source and the item's immutable UID. If the item disappears,
   that is a diagnostic, not data loss.
3. **Materialization is deliberate and happens once.** A note comes from an item only when someone
   acts on it, for example "meeting note from event" (15.11.4), or when a rule the vault owner
   configured does so on their behalf: a trusted plugin's `on_source_change` hook (see
   [Change events](#change-events)). Reading, refreshing or querying never creates notes. Each
   item or occurrence is materialized at most once, enforced through its `reference` binding.
   After that the note is ordinary vault content and is not refreshed from the item.
4. **Results are marked non-reproducible.** They depend on the device and the time of the last
   refresh. Snapshot tests, evaluated exports and publication exclude them by default. 9.41's
   publication gate treats every reference source as denied unless a profile names it.

### Replica

- One SQLite file per source, kept wherever the vault's device-local cache lives
  (`vulcan-core/src/paths.rs`). On desktop that is `.vulcan/pim/<source>.sqlite`, which is ignored
  like `cache.db`. On Android it is the private `state_root/caches/<key>/pim/`. It is a separate file
  from `cache.db`, so a cache rebuild or breaking cache migration never forces a network refetch. It
  is never synced.
- Contents: collection properties, item hrefs, ETags, raw bytes, the parsed projection, the
  sync token or CTag, and the time of the last successful refresh.
- Deleting it is always safe. The next refresh fetches everything again. Durable state never lives
  here. Publication mappings and the write journal belong in `.vulcan/integrations/` (see
  [Writes](#writes)); queries overlay pending journal entries on the replica, so the replica stays
  discardable while offline writes are pending.
- Each replica carries a **generation** that increases with every refresh that changed something.
  Agenda caches, feeds and companion views use it to tell whether they are stale.
- Every device holds its own replica. That is expected, and is why results are non-reproducible.

### Refresh

- **CalDAV/CardDAV.** Discovery follows RFC 6764: `/.well-known/` redirect, `current-user-principal`,
  then the calendar or address book home set. Refresh uses `sync-collection` (RFC 6578) with
  multiget. An invalid token means a full resync, and a 507 truncation means paging. Servers
  without `sync-collection` fall back to CTag and an ETag listing. A periodic full href and ETag
  reconcile catches tombstones a server failed to report.
- **webcal.** A conditional HTTP GET with ETag or Last-Modified. Bodies are capped (configurable,
  default 20 MiB), with timeouts and limited redirects. `webcal://` is treated as `https://`.
  Feeds whose UIDs repeat across unrelated events get stable disambiguated UIDs inside the replica,
  never on the wire.
- Refresh itself is a finite workflow: `vulcan calendar refresh`, or an `integration run`. What
  starts it is described in [Live refresh](#live-refresh).
- **Delta.** Every refresh reports the UIDs it added, changed and removed, with the new
  generation. A refresh that rebuilt the replica (the first load, a full resync after an invalid
  token, a replaced replica file) marks its delta as a `baseline`: consumers update their state
  from it but do not treat its items as news, so it never sets off reminders, hooks or
  notifications in bulk.

### Live refresh

The goal is that a change on the server shows up in Vulcan within seconds wherever the server
allows it. The daemon runs a **source watcher** for every source in the vaults it hosts; without
a daemon the CLI falls back to refresh on read. Triggers, combined:

- **JMAP push.** For a CalDAV/CardDAV source whose server also offers JMAP (found through
  `/.well-known/jmap` on the source's host with the same credentials), the watcher holds the
  session's EventSource connection (RFC 8620 §7.3; WebSocket per RFC 8887 where offered) and
  refreshes the affected sources when a `StateChange` names a calendar, event, address book,
  contact or task type of the account. JMAP is only the wake-up signal: the data still comes
  through CalDAV/CardDAV, so items keep their exact bytes and the replica stays server-neutral.
  One connection serves every source on the same account. It reconnects with backoff, and every
  (re)connect is followed by one refresh so nothing that happened while disconnected is missed.
- **Adaptive polling.** For servers without JMAP, and as a safety net while a push connection
  is down, the watcher polls with the same adaptive scheme as Git sync
  (`vulcan-daemon/src/adaptive_poll.rs`): short intervals after recent changes or local writes,
  backing off when quiet, within per-source bounds (`poll_min_seconds`, `poll_max_seconds`). A
  `sync-collection` with a current token, or a conditional webcal GET, is one cheap request.
- **Webhooks.** The daemon's signed route webhook triggers a refresh, for servers that can call
  out.
- **Refresh on read.** CLI and MCP reads refresh a source first when its last refresh is older
  than its `max_age`, unless `--offline` is given or the server is unreachable, in which case they
  answer from the replica and say how old it is.

Every daemon may run watchers for its own replicas. Side effects of changes (hooks, reminders,
notifications, note creation) run only on the route's `owner_device`, which is enforced as for
other routes (`vulcan-app/src/integrations.rs`), so two devices never both act on one change.

## Change events

A refresh with a non-empty, non-baseline delta emits a **source change**: source name, generation,
and the added, changed and removed UIDs (with RECURRENCE-IDs for overrides). It goes to:

- the agenda, feeds and companion views, which invalidate their caches;
- the reminder planner (see [Surfaces](#surfaces));
- plugins, through the post hook `on_source_change(event)`. The hook runs on the owner device only,
  only for plugins whose permission profile can read the source, and receives item projections
  through `vault.calendar` and `vault.contacts`, not in the payload. A trusted plugin may create
  notes from it; that is configured materialization (condition 3 above), so it must go
  through the binding check that allows one note per item or occurrence. Hooks also receive
  baseline deltas, marked as such, and ignore them unless they opt in.
- the agent hub, as a `source.changed` record carrying only the source name, generation and
  counts. Hub streams may live on a remote store (PicoMQ), and condition 1 forbids sending item
  content there. Subscribers read the items through the normal scoped surfaces.

## Data model

### Items and the parser

Items keep their exact bytes. Vulcan's own content-line layer does the following:

- It unfolds lines while keeping their original byte spans.
- It parses properties, parameters and vCard groups, including properties it does not know.
- It edits by rewriting only the touched lines and re-folding them at 75 octets on UTF-8 character
  boundaries, never by re-serializing the whole item.

The typed projection (events, overrides, alarms, contacts with their emails, phones, addresses,
birthday and organization) is derived from those lines. It understands both vCard 3.0 and 4.0, and
iCalendar 2.0. `PHOTO` is never indexed or rewritten.

No third-party parser is used at run time:

- `calcard` 0.3.14 is the last permissive release (later versions are AGPL in the Stalwart
  monorepo) and is built on chrono.
- `icalendar` is builder-first and makes no claim to round-trip fidelity.

Both may serve as differential-test oracles in dev-dependencies.

### Recurrence and time zones

Vulcan includes its own recurrence engine in `vulcan-core`, built on jiff:

- The full RFC 5545 RRULE grammar: every BYxxx rule with the §3.3.10 expand/limit table, plus
  BYSETPOS, WKST, COUNT and UNTIL.
- The set layer: RDATE, EXDATE, RECURRENCE-ID overrides, RANGE=THISANDFUTURE, and expansion within
  a bounded window.
- TZID resolution: IANA names, a table mapping Windows zone names to IANA, and a fallback that
  evaluates VTIMEZONE definitions with no IANA match.
- Floating and all-day events are their own kinds and are never coerced to UTC.

The existing task recurrence code (`vulcan-core/src/tasks/recurrence.rs`) is date-only and stays
as it is. Moving tasks onto the new engine is a separate decision.

Conformance comes from a corpus:

- the RFC 5545 §3.8.5.3 examples;
- goldens generated offline with python-dateutil and ical4j;
- real exports from Stalwart, Google, Apple and Outlook;
- DST gaps and overlaps, UNTIL in UTC against a local DTSTART;
- overrides moved into and out of the window, and cancelled overrides;
- Windows TZIDs, VTIMEZONEs with no IANA match, and limits on unbounded rules.

### Vault-native records

Data under local authority uses a small native schema with plain keys, typed through mdbase:

- **Events:** `start`, `end`, `all_day`, `timezone`, `rrule`, `location`, `uid`.
- **People:** `email`, `phone`, `birthday`, `organization`, `uid`.

Vault-owned events are single or use a simple RRULE without overrides. An event that needs
overrides belongs in a collection under remote authority.

Plugin formats are adapters over these schemas, never the canonical model. This follows the
TaskNotes precedent of design document "Native capabilities and compatibility adapters":

- **Full Calendar Remastered event notes.** The flat and `rrule` shapes, overrides as child notes
  linked by `recurringEventId`, and its filename-based identity. Its settings importer brings over
  calendar source URLs and names, never credentials.
- **VCF Contacts person notes** (OBS.5), with loss reports before writing. Person notes are contact
  notes: any `type: person` note reads and writes as a contact record in native keys, and notes in
  either key format take part in person matching. `vulcan contact import-vcf` finds a card's person
  note by UID, then by email and name with ambiguity skipped, never by path; a vCard file is an
  export rather than a collection, so cards missing from a later file leave their notes alone
  (`docs/guide/contacts.md` "Person notes").

Adapters read and write the plugin's fields in place. Migrating to the native keys is explicit and
can be dry-run.

## Linking notes and items

- A note links to a remote item through a 15.2 `reference` binding: the source plus the item's
  UID, and the RECURRENCE-ID for one occurrence of a series. It is authored relationship intent,
  not a sync marker.
- Inside the vault, people link to the event note or person note with ordinary wikilinks, so the
  graph works in Obsidian without Vulcan.
- Contacts can also be matched by email address, then by name, with a diagnostic when several match.
  Backlinks go both ways: a contact shows its person note and the meetings it appears in.

## Surfaces

- **Agenda.** `vulcan-app/src/agenda.rs` (`VaultAgenda`) gains calendar events and birthdays from
  vCards next to tasks and daily-note events, and the open tasks of task-list sources (see
  [Task lists](#task-lists)). Its consumers are the CLI, MCP, the chat bot's agenda and digest,
  reminders, and `calendar free`, which finds open slots of a given length in a window.
- **Reminders.** Reminders for source events are configurable per source and per recipient, and
  off by default because phones already ring for their own alarms: `none`; `alarms`, which mirrors
  the item's VALARMs; or rules such as "15 minutes before every timed event" or "the morning of
  each birthday". They are planned by the chat bot's reminder ledger
  (`vulcan-app/src/chat/reminders.rs`) on the owner device, replanned on every change event, and
  delivered through its channels.
- **JS API.** The scripting runtime gains `vault.calendar` (`sources()`, `agenda({from, to})`,
  `events({source?, from, to, query?})`, `event(source, uid, recurrenceId?)`, `free({from, to,
  minutes})`, and `tasks({source?, status?})` for task-list sources) and `vault.contacts`
  (`search(text)`, `get(source, uid)`, `forNote(note)`). Reads need the `strict` tier and the profile's
  `sources.read`; results carry `reproducible: false`, and reproducible renders get the existing
  notice instead of data. Writes go through `vault.calendar.plan()` / `vault.contacts.plan()`,
  which return a preview to apply, need `sources.write` for the operation and enter the write
  journal; they are deliberately separate from `vault.plan()` and `vault.transaction()`, which
  are atomic over vault files and cannot be over a network. DataviewJS gets `dv.calendar()` and
  `dv.contacts()` over the same functions; DQL's `FROM` is not extended, so Dataview syntax stays
  compatible.
- **CLI and MCP.** `calendar list|refresh|agenda|free|conflicts`, `event show|create|update|delete`,
  `task list|create|complete|update` for task-list sources (`task list` is implemented as
  `calendar tasks`, so it does not sit next to `tasks`, which manages TaskNotes), `contact search|show|update`, plus the
  stateless `calendar inspect|expand <file.ics>` from 15.11.1. `event create --from invite.ics`
  creates an event from a received invitation, without its attendees. All commands work without the daemon and support `--output json`. Mutating commands
  support `--dry-run`.
- **Queries.** Calendar and contact sources for DQL and Bases (the Bases custom-source precedent
  of 4.5.1). Their results carry the non-reproducible mark.
- **Agenda feed.** The daemon's `tasks.ics` grows into a read-only agenda feed with the same
  feed-token model. Any calendar app or plugin can subscribe to it.
- **Obsidian.** Obsidian sees only vault files, so the split is:
  - Calendar plugins such as Full Calendar Remastered talk to the CalDAV server directly. Vulcan
    reads the same server separately. Neither relays through the other.
  - The companion plugin (`integrations/obsidian-vulcan`) gains a person panel ("events and notes
    with this person") and an agenda view, over loopback on the daemon's device. Remote use follows
    the established pattern: the loopback daemon behind a path-limited HTTPS proxy, with a read-only
    `vat_` token, never the companion credential. The token has the `read` scope
    (`vulcan vault token create <wiki> --read-only`), which the daemon refuses every non-`GET`
    method; the proxy (`integrations/obsidian-vulcan/proxy/Caddyfile`) forwards only
    `GET /capabilities`, `/{id}/calendar/agenda`, `/{id}/calendar/generations`, and
    `/{id}/contacts/person`. Before its first read the companion checks `credential` in
    `GET /capabilities` and refuses a `vault` or `device` credential or a token of another wiki.
  - Vulcan never writes generated agendas into notes.
- **Permissions.** Permission profiles gain per-collection read and write scopes. Remote principals
  (MCP remotes, REST tokens) are denied calendar and contact collections unless their profile names
  them. This applies from the first slice that reads remote data. Write scopes are per operation:
  `sources.write` names the sources a profile may write at all, and an optional
  `sources.operations` map narrows each source to `create`, `update`, `delete` and `complete`
  (tasks). A profile can also require confirmation (`sources.confirm`): writes are then planned and
  shown, and a person approves them in the CLI, the companion or the bot before they enter the
  journal. The defaults for remote principals are no delete and confirmation required; text from
  shared calendars and feeds is untrusted input to agents.

## Writes

Writes to remote-authority collections are a route action, not an ad hoc client call:

1. Vulcan generates the UID and derives the href from it, so a retried PUT cannot create a duplicate.
2. The pending create or edit is journaled under `.vulcan/integrations/<route>/` before any mutation,
   as Outline's pending creates are.
3. A create sends `If-None-Match: *`. An edit sends `If-Match` with the replica's ETag. After a 412,
   Vulcan refetches the item. It applies the edit again only if none of the touched properties
   changed meanwhile, and otherwise reports a conflict.
4. Every write is followed by a GET of the result, because servers may return the item in a
   different vCard version or with normalized properties. Each collection pins one vCard version
   in `address-data`.
5. **Offline.** A write never needs the server at the time it is made. The journal entry is the
   commitment: it records the operation, the target, the base ETag, and for edits the touched
   properties with their old and new values. The writer replays it at once when online and
   otherwise on the next successful contact (the watcher's reconnect, a refresh, or a backoff
   timer). Until then queries overlay pending entries on the replica, marked `pending`, so the
   agenda, the bot and agents see their own writes. The journal lives on the device that made the
   write, in its device-local integration state outside the replica, so deleting the replica never
   loses a pending write, and that device replays it. Unlike route runs, write-through is not
   limited to the route's `owner_device`: the `owner_device` rule exists so that only one device
   allocates remote identities, and here the UID and href are derived before the first attempt,
   so two devices cannot create duplicates. `owner_device` still decides who runs side effects.
6. **Replay and conflicts.** A create is safe to repeat because of step 1. An edit or delete whose
   `If-Match` fails is rebased: Vulcan refetches the item and reapplies the edit if none of its
   touched properties changed on the server since the base; a delete of an item that is already
   gone succeeds. Otherwise the entry becomes a **conflict**: it stays in the journal, is reported
   through `calendar conflicts`, `vulcan doctor`, a change notification and the bot, and is
   resolved by keeping the server's version, reapplying the local change over it, or saving the
   local version as a new item. Nothing is dropped silently. Entries older than a configurable age
   are reported as stale but never discarded without a decision.
7. After a successful write, the re-GET updates the replica directly and the entry leaves the
   journal, so reading one's own write never waits for the next refresh.

Limits for the first write slice:

- **Creating events:** single or with a simple RRULE, without attendees. A create may carry
  alarms, so events created by agents or the bot ring on phones.
- **Event properties that may be edited:** summary, start/end, location and description. On a
  time change Vulcan bumps `SEQUENCE`, and on every edit it updates `DTSTAMP` and `LAST-MODIFIED`.
  It adds a `VTIMEZONE` when it introduces a TZID.
- **Deleting:** whole items without `ORGANIZER` or `ATTENDEE`, and single occurrences of a series
  by adding an `EXDATE` (and removing a matching override).
- **Refused edits:**
  - any write to an event with `ORGANIZER` or `ATTENDEE`, since a scheduling server would send
    iTIP mail;
  - time edits to anything with `RRULE` or `RECURRENCE-ID`;
  - edits to existing alarms.
- **Tasks:** create, complete and reopen (`STATUS`, `COMPLETED`, `PERCENT-COMPLETE`), and edit
  summary, due date, priority and description. Completing a recurring task follows RFC 5545: the
  client advances `DTSTART`/`DUE` to the next occurrence rather than marking the series done.
- **Contact properties that may be edited:** FN/N, EMAIL, TEL, ADR, NOTE, BDAY, ORG and
  CATEGORIES, in both vCard dialects. A grouped property (Apple's `item1.EMAIL` with
  `item1.X-ABLabel`) is replaced or removed together with its group siblings.
- **Gating:** per-collection write scopes, and a mandatory dry-run preview on agent surfaces.

Writes to local-authority data edit the notes; publication follows (15.11.6).

## Task lists

CalDAV task lists (calendars whose component set includes VTODO) are sources like calendars, with
`connector = "caldav"` and the same replica, live refresh and write journal. The projection gains
tasks: summary, status, due, start, completion, priority, categories, parent (`RELATED-TO`) and
recurrence, expanded by the same engine.

There are two classes of tasks, and nothing merges them:

- **TaskNotes** stay vault-authoritative, as today. Phones see them through `tasks.ics` and
  `agenda.ics`, and the bot's Done button completes them.
- **Server task lists** (a shared shopping list, phone reminders) are remote-authority sources:
  shown in the agenda and by `vault.calendar.tasks()`, and changed through write-through.

An optional route can treat one server list as an inbox: on the owner device it turns each new
task into a TaskNote once, with a `reference` binding, and then completes or deletes the server
task. No collection is ever synchronized both ways. Implemented as `task_inbox`; see [Task inbox](#task-inbox).

## Coexisting clients

- Only one tool should write the tasks (VTODO) of a collection besides the phones and people
  using it. Full Calendar Remastered, TaskNotes CalDAV, Vulcan's write-through and a future Vulcan
  publication each write VTODO. Vulcan's diagnostics warn when more than one is configured against
  the same collection.
- A feed that a server-side job already mirrors into a CalDAV calendar (for example vdirsyncer)
  must not also be read as a `webcal` source, or its events appear twice. `vulcan doctor` warns
  when two sources hold the same UIDs.
- Some clients rewrite whole components on edit. As of 2026-11, Full Calendar Remastered rebuilds
  each VEVENT from its own model (`src/providers/ics/formatter.ts`). It drops ATTENDEE, ORGANIZER,
  SEQUENCE, STATUS, CATEGORIES and X- properties, and reduces alarms to "minutes before". The user
  guide advises marking shared calendars read-only in such clients.
- `vulcan doctor` flags plugin settings that would put DAV credentials in synced files. An example
  is Full Calendar's plaintext-credential option in `data.json`.
- A Vulcan-published collection that a plugin also shows next to the source notes appears twice.
  The settings importer detects this and warns.

## Placement

- **`vulcan-core`:** the content-line layer, typed projection, recurrence engine, index schema and
  query sources. It stays synchronous and uses no networking crates.
- **`vulcan-app`:**
  - the blocking DAV and webcal client: reqwest blocking with hand-written PROPFIND/REPORT bodies
    and an XML crate;
  - replica management, write planning and journals, beside `publish/outline/`;
  - adapters and settings importers.

  `libdav` (ISC) is async over hyper; at most its request types may be borrowed after a spike.
- **`vulcan-cli`:** thin commands.
- **`vulcan-daemon`:** the source watchers (JMAP EventSource client, adaptive polling, webhook
  triggers) and journal replay, change-event fan-out to the reminder planner, plugins and the hub,
  the agenda feed, and companion endpoints. JMAP is used only for session discovery and push; no
  JMAP data methods are called.
- **Configuration:**
  - Sources and routes use `[integrations.profiles.<name>]` and `[integrations.routes.<name>]`
    (15.3) in the shared config. A source is a route with `connector = "webcal"`, `"caldav"` or
    `"carddav"`, `direction = "pull"` and `authority = "remote"`; the route name names the
    replica.
  - Endpoint overrides and credential references live in device-local config, never in synced
    files. Secrets are held by environment variables or `vulcan-secrets`.

## Implementation notes

Settled 2026-12-08 so that 15.11.5, 15.11.7 and 15.11.8 can be built without further design
decisions. Names and defaults here are binding unless an implementation finds them unworkable; then
change this section in the same commit and say why.

### Configuration

New route fields, valid only on `webcal`, `caldav` and `carddav` routes. Declare them in the
connectors' descriptors (`vulcan-app/src/integrations/connectors.rs`) so other connectors reject
them, and regenerate `docs/reference/connectors.md` and `docs/reference/config.md`:

```toml
[integrations.routes.personal]
connector = "caldav"
profile = "stalwart"
direction = "pull"
authority = "remote"
owner_device = "<device id of the hub>"
max_age_seconds = 300        # refresh on read when older; default 300 (webcal 3600)
poll_min_seconds = 30        # adaptive polling bounds; defaults 30 and 900 (webcal 900 and 3600)
poll_max_seconds = 900
push = "auto"                # "auto" (JMAP when discovered), "jmap" (required), "off"

[integrations.routes.personal.reminders]
mode = "rules"               # "none" (default), "alarms", "rules"
rules = [
  { before = "15m", kinds = ["timed"] },
  { at = "08:00", kinds = ["all_day", "birthday"] },
]
recipients = ["eric"]        # bot users by hub_human or Telegram id; empty or unset means every user with reminders on

[integrations.routes.shopping]
connector = "caldav"
# ... as above ...
task_inbox = { folder = "Inbox/Tasks", after = "complete" }   # optional; "complete" or "delete"
```

- Rule kinds are `timed`, `all_day`, `birthday` and `task` (task-list sources with a due time).
  `before` takes the duration syntax of `bot.reminders.snooze_options`; `at` is a local time on the
  day of the item. Message privacy follows `bot.reminders.privacy`.
- `task_inbox` requires `owner_device` and a task-list source.
- Profiles keep their existing `url`/`url_env`, `username`, `password_env`/`token_env`. JMAP
  discovery uses the same credentials; there is no separate JMAP profile.

Permission profiles extend the existing `sources` scope (`vulcan-core/src/permissions.rs`,
`PermissionGrant::sources_read|sources_write`):

```toml
[permissions.profiles.agent]
sources = { read = "all", write = ["personal", "shopping"], operations = { personal = ["create", "update"] }, confirm = "remote" }
```

- `operations` maps a source to a subset of `create`, `update`, `delete`, `complete`. A writable
  source missing from the map allows all four for local principals (CLI, plugins, scripts, the
  bot) and all but `delete` for remote principals (MCP remotes, REST tokens).
- `confirm` is `"none"`, `"remote"` (the default: remote principals only), `"all"`, or a list of
  source names. If `PermissionGuard` cannot tell a remote principal from a local one, add that
  distinction to the guard rather than to each surface.
- Stored grants without the new fields keep today's behaviour: deny.

### Refresh delta and generation

- `refresh_source`/`refresh_route` (`vulcan-app/src/pim/sources.rs`) return a `RefreshReport`
  with counts today. Extend it with `generation: u64` and `delta: SourceDelta { baseline: bool,
  added, changed, removed: Vec<ItemKey> }`, where `ItemKey { uid, recurrence_id: Option<String> }`.
  `calendar refresh --output json` prints them.
- The generation lives in the replica's metadata (`vulcan_core::pim::replica`) and increases only
  when the delta is non-empty. A replaced replica starts from the previous file's generation plus
  one when it can be read, so consumers never see the counter go backwards.
- Changed means the ETag (or, for webcal, the item bytes) changed. An override added to or removed
  from a series is a change of the series' master key plus the override's key.

### Source watcher

- Lives in `vulcan-daemon` as the `worker.source-watcher` service: one adaptive schedule per enabled source route of each hosted vault, one thread per running refresh (the daemon's workers are threads, not tokio tasks; changed from the original plan for that reason).
  Refreshes run through the same route lock as `integration run`, so CLI and
  daemon never refresh one replica at once. Triggers within 2 seconds of each other share one
  refresh.
- Adaptive polling reuses `vulcan-daemon/src/adaptive_poll.rs`: after a change or a local write
  the interval drops to `poll_min_seconds`, then doubles on quiet refreshes up to
  `poll_max_seconds`. While a JMAP connection is healthy, polling runs at `poll_max_seconds`
  only.
- JMAP: fetch the session from `https://<profile host>/.well-known/jmap` (follow redirects on the
  same host). Open `eventSourceUrl` with `types=*`, `closeafter=no`, `ping=60` using the existing
  reqwest dependency and a small hand-written `text/event-stream` parser; add no crate unless that
  proves impractical. One connection per session URL and username, shared by every route on it.
  On a `state` event, refresh the routes of that account whose kind matches a changed type
  (`Calendar`, `CalendarEvent`, `Task*` for CalDAV; `AddressBook`, `ContactCard` for CardDAV),
  and every route of the account if a type is not recognized. Mail types (`Email`, `Mailbox`,
  `Thread` and the like) are recognized as irrelevant so a busy mailbox wakes nothing; this keeps
  `types=*` usable. Implemented in `vulcan-app/src/pim/jmap.rs` (`concerns`) and
  `vulcan-daemon/src/jmap_push.rs`. The route field `push` is off when unset until the spike
  results are recorded here; then `auto` becomes the default. Two missed pings or a closed
  stream count as a disconnect: back off from 1 s to 5 min, and refresh once after every
  reconnect. With `push = "auto"`, a server without a JMAP session (404 or no `eventSourceUrl`)
  is remembered for an hour before trying again.
- Refreshes by the watcher and on read update this device's own replica and do not check `owner_device` (only side effects do). `calendar refresh` and `integration run` keep their owner check.
- `vulcan daemon status` and `calendar list` show each source's trigger state (push connected,
  polling interval, last refresh, last error).

### Change event fan-out

- Fan-out happens in the process that ran the refresh, after the replica commit, and only if that
  device is the route's `owner_device` (or the route has none and the vault has one daemon).
  Other devices refresh their replicas silently.
- Implemented (2026-12-25) in `vulcan-app/src/pim/fanout.rs`, called by `refresh_route` after the
  route run finishes, so hooks run outside the route lock. The owner check is
  `ensure_route_owner`: a route without `owner_device` is the single-device case and fans out
  wherever it refreshes (validation already warns about multi-device routes without an owner).
  `RefreshReport.fan_out` (in `calendar refresh --output json`) reports the hub record, each hook's
  outcome (`ran`, `failed`, `skipped` with the reason) and diagnostics; fan-out never fails the
  refresh.
- Hub: add `HubEvent::SourceChanged(SourceChangedData)` beside `WikiChanged` in
  `vulcan-app/src/hub/record.rs`, with `vault`, `source`, `generation`, `baseline` and the three
  counts, and nothing else. Subscriptions address it as `source:<name>`. Implemented as a path
  term `source:<name>` or `source:*` of `subscribe` (so the MCP tool keeps its arguments); `vault`
  is the vault's directory name, records are written only when a subscription names the source,
  and never for baselines (schema `docs/specs/agent-hub-schemas/hub.source.changed.v1.json`).
- Plugin hook: `on_source_change(event, ctx)` is a post hook. Payload:
  `{ kind: "source_change", source, connector, generation, baseline, added, changed, removed }`,
  each list holding `{ uid, recurrence_id? }`. Registration as for other hooks
  (`events = ["on_source_change"]`), plus `source_change_baseline = true` to also receive
  baseline deltas. The plugin's profile must read the source or the hook is skipped with a
  diagnostic. A thrown error is logged and shown as the plugin's last failure in `vulcan plugin
  list` (add that column); the refresh still succeeds and the hook is not retried. Implemented
  (2026-12-25): failures of every post hook are kept in `plugin-failures.json` in the vault's
  operational state directory. Hooks need a trusted vault like every plugin, and a trusted
  scheduled run (pinned files active) skips them, since its digest does not bind plugin scripts.
- Note creation from hooks goes through `vault.calendar.materialize(source, uid, recurrenceId?,
  { path?, template? })`, which shares `vulcan-app/src/pim/meeting.rs`'s binding check (one note
  per item or occurrence; a second call returns the existing note instead of failing) and needs
  the `fs` tier. Implemented (2026-12-25) with the JS API (15.11.8): hooks read the items with
  `vault.calendar.event()` and `vault.contacts.get()`; the payload still carries keys only.
- Agenda and feed invalidation: neither holds a cache (agenda reads and `agenda.ics` read the
  replicas per request, served `no-store`), so there is nothing to drop. Every agenda read reports
  each source's `generation` in `sources[]` (CLI, MCP, REST), which live views compare to know
  when to refetch (15.11.7, live companion views).
- Live companion views (implemented 2026-12-25): `GET /{id}/calendar/generations` returns each
  readable source's generation and refresh time without reading items, and the companion's agenda
  and person views poll it every 15 s while open and refetch when a generation moves. A poll, not a
  push, because a refresh run by the CLI (refresh on read) changes the replica outside the daemon
  and only a comparison of generations sees it; the endpoint is one metadata read per source.
  Hidden sources are absent from the response, as missing ones are.
- `vulcan doctor` (implemented 2026-12-25, `vulcan-app/src/pim/doctor.rs`, section `sources`, also
  in `GET /{id}/doctor`): `source-refresh-failed` for a recorded `last_error`; `stale-source` when
  the last successful refresh is older than 4 × max(`max_age_seconds`, `poll_max_seconds`), so a
  CalDAV source with defaults after an hour and a webcal one after four; `duplicate-source-uid`
  for a UID stored in several items of one source (after the replica's own disambiguation of
  reused feed UIDs) and for each pair of same-kind sources sharing UIDs, with up to three
  examples. Only enabled sources the profile reads and that have a replica on this device count.
- Document the hook in `docs/reference/js-api/plugins.md`.

### Reminders

- Implemented (2026-12-25). `vulcan-app/src/pim/reminders.rs` plans a source's reminders from
  its replica; `chat::reminders::add_source_reminders` adds them to a bot user's reminder plan,
  which the Telegram bot builds every minute and reuses while its inputs hold. The inputs include
  the generation of every source with reminders on, so a refresh that changed a source, by the
  watcher, a read or the CLI, replans at the next check: comparing generations replaces a separate
  change-event subscription and catches refreshes in other processes.
- The window is the bot's `catch_up_window` before now to 48 hours after it. Only enabled sources
  the user's profile may read (`sources.read`), that this device owns (`ensure_route_owner`), and
  whose `recipients` name the user (its `hub_human` or Telegram id; empty means everyone with
  reminders on) are planned.
- Ledger keys are `pim:<source>:<uid>:<start>:<rule>` (`rule<i>` for rules, `alarm<i>` for
  alarms; the start is the instant, or the date for all-day items and birthdays), so replanning
  never sends twice and a moved occurrence gets a new key: unsent, the old one is dropped; sent,
  its message is edited ("Moved to …" when the item key `pim:<source>:<uid>:<recurrence-id>` is
  still planned, else "No longer in the calendar"). Sent entries that fall out of the window are
  retired without editing; entries of a source whose replica could not be read are left alone.
- Baselines: a refresh with a baseline delta records `baseline_unix_seconds` in the replica.
  Reminders that came due before it are planned (so a sent message is not resolved by a resync)
  but marked silent and recorded as expired, never sent. A first load therefore plans everything
  upcoming and sends nothing already due.
- `mode = "alarms"` plans one reminder per `DISPLAY` or `AUDIO` VALARM with a relative or
  absolute trigger (nominal days follow the vault zone's calendar), up to 7 days before the
  occurrence, and ignores alarms with `ACKNOWLEDGED` set.
- Rules apply to `timed` and `all_day` events and to contact `birthday`s (`at` on the day, or
  `before` its midnight; a 29 February birthday counts on 28 February in other years). `task`
  validates for CalDAV routes but plans nothing until task-list sources (15.11.8) are projected.
- Messages: `📅 <title>` (or `🎂 <name>'s birthday (<age>)`), then the source and location under
  `bot.reminders.privacy = "full"`, then the item's start; no buttons. Path-based
  `privacy_overrides` do not apply to sources.

### Task inbox

- Implemented (2026-12-25) in `vulcan-app/src/pim/inbox.rs`. `task_inbox = { folder, after }`
  is a `caldav`-only route field (`folder` defaults to the `TaskNotes` tasks folder, `after` to
  `complete`); validation requires `owner_device` and a vault-relative folder.
- Runs: `vulcan calendar inbox [<source>...] [--dry-run] [--no-commit] [--offline]` refreshes
  each source and runs its inbox under the caller's permission profile, and `refresh_route`
  runs it after every refresh on the owner device (the daemon's watcher, reads, `calendar
  refresh`, `integration run`) under the vault's default profile, reported in
  `RefreshReport.task_inbox` and never failing the refresh. Live runs need the owner device and
  `sources.read` and `sources.write` for the source plus write access to the folder; dry runs
  plan without writing or contacting the server.
- Each open, non-recurring `VTODO` without a ledger entry becomes a `TaskNote` (through the
  `tasks add` path, without NLP): summary as title, `DUE` as due, `DTSTART` as scheduled (dates
  stay dates, times become local times of the vault zone), `PRIORITY` 1–4/5/6–9 as the vault's
  `high`/`normal`/`low` priority when configured, `CATEGORIES` as tags, `DESCRIPTION` as the
  body, and `vulcan.bindings[]` with a `reference` binding (`remote_type = "task"`). Recurring
  tasks (`RRULE`, `RDATE` or overrides) are skipped with a diagnostic, since completing them
  would advance them rather than end them; cancelled ones are ignored.
- Idempotency: a ledger at `integrations/pim/<route>/inbox.sqlite` in the operational state
  directory (owner-only, never synced), keyed by UID, records `creating` with the planned path
  before the note is written, `noted` once it is, and `done` after the server write. A rerun
  resumes from the ledger; with no ledger entry, a note already bound to the task (synced from
  another device, or after the ledger was lost) is adopted instead of creating a second one.
- The server write waits until the note is committed: in a Git vault the note must be tracked
  and unchanged against `HEAD` (immediate or batched auto-commit, or a manual commit; until then
  the item reports `waiting_for_commit`); outside Git, written is enough. `after = "complete"`
  `PUT`s the replica's item with `STATUS:COMPLETED`, `COMPLETED`, `PERCENT-COMPLETE:100` and fresh
  `DTSTAMP`/`LAST-MODIFIED` (`vulcan_core::pim::todos::complete_todo`, every other byte kept);
  `after = "delete"` sends `DELETE`. Both carry `If-Match` with the replica's `ETag`. A 412 leaves
  the entry `noted` (`changed`) for the next run after a refresh; 404 or 410 counts as done; other
  failures are reported per item and retried on the next run. These are the inbox's own
  conditional writes, not the write journal below, which is still on hold (15.11.5).

### Write journal

- One SQLite file per route under `VaultPaths::operational_state_dir()` at
  `integrations/pim/<route>/journal.sqlite`, owner-only, device-local, never synced.
- Table `entries`: `id` (ULID), `created_at`, `principal`, `operation` (`create`, `update`,
  `delete`, `complete`, `reopen`), `uid`, `recurrence_id`, `href`, `base_etag`, `new_bytes` (for
  creates), `patch` (JSON: touched property names with old and new content lines), `state`,
  `attempts`, `next_attempt_at`, `last_error`, `resolved_at`.
- States: `awaiting_confirmation` (needs approval), `pending` (to replay), `conflict` (412 that
  could not be rebased), `failed` (any other refusal, such as 403, 415 or a validation error),
  `done`. Done and rejected entries are kept for 30 days for `calendar journal`, then pruned.
- Replay order is creation order per item. Backoff starts at 30 s and doubles up to 15 min; a
  watcher reconnect or successful refresh replays at once. Entries older than 7 days that are not
  done are reported by `vulcan doctor` and the bot as stale.
- Overlay: queries apply `pending` entries over the replica and mark the items
  `pending: true`. Items with a `conflict` entry show the server version with
  `conflict: "<entry id>"`. `awaiting_confirmation` entries are not overlaid.
- Commands (CLI, with MCP equivalents where noted):
  - `calendar journal [--route] [--state]` (MCP `calendar_journal`);
  - `calendar approve|reject <id>` (companion and bot buttons; not exposed to remote principals);
  - `calendar conflicts` and `calendar conflicts resolve <id> --keep server|local|copy`, where
    `copy` creates the local version as a new item with a new UID;
  - `calendar replay [--route]`.
- MCP and JS writes return `{ status: "applied" | "pending" | "awaiting_confirmation", entry,
  item? }`. Agent surfaces call with `dry_run: true` first and show the preview; the write call
  then repeats the same arguments.

### Steps that need Eric

These cannot be done by an agent alone. When an implementation reaches one, it stops, says what is
needed, and continues with the remaining items:

- an app password for the Stalwart account, stored where the hub's daemon reads environment
  variables, and the Mimir source routes with the hub's device ID as `owner_device`;
- credentials for `VULCAN_TEST_DAV_URL`, `VULCAN_TEST_DAV_USER` and `VULCAN_TEST_DAV_PASSWORD`
  for running the live tests against Stalwart, and for the JMAP spike;
- the JMAP spike's results (which `StateChange` types appear when an event, a contact and a task
  change, and whether the stream survives the reverse proxy for 30 minutes), to be recorded in
  this section before the push trigger is merged.

## Tests

- Corpus and goldens for the parser and recurrence engine. Byte-exact round trips for untouched
  items, and minimal diffs for patched items.
- CalDAV and CardDAV integration against Stalwart and Radicale in CI:
  - discovery, sync tokens, token invalidation and truncation;
  - missing tombstones and the full reconcile;
  - 412 races, retried creates, and vCard version pinning;
  - offline writes replayed after reconnect, rebased edits, and conflicts;
  - JMAP push against Stalwart: wake-up on change, reconnect with catch-up refresh, and the
    polling fallback while the push connection is down.
- Baseline deltas never trigger reminders, hooks or notifications. Side effects run only on the
  owner device.
- Replica deletion between runs gives identical query results after refresh. Removing `cache.db`
  never touches the replica.
- Permission denial for remote principals. Exclusion from publication and snapshots.
- Adapter round trips for Full Calendar Remastered notes and VCF Contacts, with loss reports.

## Decisions (2026-12-08)

- The device that runs the chat bot and MCP servers (citadel at the time) is the owner device for
  calendar and contact routes, and so runs side effects and replays the write journal.
- As close to realtime as possible: JMAP push where the server offers it, adaptive polling
  otherwise.
- Trusted plugin hooks may create notes from source changes.
- Reminders for source events are configurable.
- CalDAV task lists are in scope.
- Writes work offline, with journaled replay and visible conflicts.
- Write permissions are configurable per source and operation.
- Publication (15.11.6) is deferred until it is needed.

## Open questions

- Whether a person note or the vCard leads for contact details. This decides whether OBS.5 or
  15.11.5 comes first for contacts.
- How much Obsidian mobile matters, which decides how early remote companion views land.
- Whether TaskNotes recurrence should eventually move to the new engine.
- Which JMAP `StateChange` types Stalwart reports for calendars, contacts and tasks, and whether
  its EventSource survives the reverse proxy; a spike settles both before the push trigger is
  built.
