# Calendars and contacts

Status: design contract for Roadmap 15.11, agreed 2026-11-30 after review. 15.11.1, the
network-free core, is implemented in `vulcan_core::pim` together with `vulcan calendar
inspect|expand`. Sources, replicas, linking, views, writes and publication (15.11.2 onwards) are
not built yet. The open questions at the end do not block 15.11.2.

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
3. **Materialization is explicit and happens once.** A note comes from an item only when someone acts
   on it, for example "meeting note from event" (15.11.4). After that the note is ordinary vault
   content and is not refreshed from the item.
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
  here. Publication mappings and write journals belong in `.vulcan/integrations/` (see
  [Writes](#writes)).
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
- Refresh is a finite workflow: `vulcan calendar refresh`, or a scheduled `integration run`. The
  daemon schedules it through vault schedules (`docs/specs/scheduled-execution.md`); there is no
  connector-specific timer.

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
- **VCF Contacts person notes** (OBS.5), with loss reports before writing.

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
  vCards next to tasks and daily-note events. Its consumers are the CLI, MCP, the chat bot's agenda
  and digest, and reminders.
- **CLI and MCP.** `calendar list|refresh|agenda`, `event show|create|update|delete`,
  `contact search|show|update`, plus the stateless `calendar inspect|expand <file.ics>` from
  15.11.1. All commands work without the daemon and support `--output json`. Mutating commands
  support `--dry-run`.
- **Queries.** Calendar and contact sources for DQL and Bases (the Bases custom-source precedent
  of 4.5.1). Their results carry the non-reproducible mark.
- **Agenda feed.** The daemon's `tasks.ics` grows into a read-only agenda feed with the same
  feed-token model. Any calendar app or plugin can subscribe to it.
- **Obsidian.** Obsidian sees only vault files, so the split is:
  - Calendar plugins such as Full Calendar Remastered talk to the CalDAV server directly. Vulcan
    reads the same server separately. Neither relays through the other.
  - The companion plugin (`integrations/obsidian-vulcan`) gains a person panel ("events and notes
    with this person") and an agenda view. They start on desktop over loopback. Remote use follows
    the established pattern: the loopback daemon behind a path-limited HTTPS proxy, with a read-only
    `vat_` token, never the companion credential.
  - Vulcan never writes generated agendas into notes.
- **Permissions.** Permission profiles gain per-collection read and write scopes. Remote principals
  (MCP remotes, REST tokens) are denied calendar and contact collections unless their profile names
  them. This applies from the first slice that reads remote data.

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
5. Writes are synchronous and need the server to be reachable. There is no offline queue, which
   would make the replica non-discardable.

Limits for the first write slice:

- **Event properties that may be edited:** summary, start/end, location and description. On a
  time change Vulcan bumps `SEQUENCE`, and on every edit it updates `DTSTAMP` and `LAST-MODIFIED`.
  It adds a `VTIMEZONE` when it introduces a TZID.
- **Refused edits:**
  - any write to an event with `ORGANIZER` or `ATTENDEE`, since a scheduling server would send
    iTIP mail;
  - time edits to anything with `RRULE` or `RECURRENCE-ID`;
  - edits to alarms.
- **Contact properties that may be edited:** FN/N, EMAIL, TEL, ADR, NOTE, BDAY, ORG and
  CATEGORIES, in both vCard dialects. A grouped property (Apple's `item1.EMAIL` with
  `item1.X-ABLabel`) is replaced or removed together with its group siblings.
- **Gating:** per-collection write scopes, and a mandatory dry-run preview on agent surfaces.

Writes to local-authority data edit the notes; publication follows (15.11.6).

## Coexisting clients

- Only one tool should write the tasks (VTODO) of a collection. Full Calendar Remastered, TaskNotes
  CalDAV and a future Vulcan publication each write VTODO. Vulcan's diagnostics warn when more than
  one is configured against the same collection.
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
- **`vulcan-daemon`:** scheduling through vault schedules, the agenda feed, and companion
  endpoints.
- **Configuration:**
  - Sources and routes use `[integrations.profiles.<name>]` and `[integrations.routes.<name>]`
    (15.3) in the shared config. A source is a route with `connector = "webcal"`, `"caldav"` or
    `"carddav"`, `direction = "pull"` and `authority = "remote"`; the route name names the
    replica.
  - Endpoint overrides and credential references live in device-local config, never in synced
    files. Secrets are held by environment variables or `vulcan-secrets`.

## Tests

- Corpus and goldens for the parser and recurrence engine. Byte-exact round trips for untouched
  items, and minimal diffs for patched items.
- CalDAV and CardDAV integration against Stalwart and Radicale in CI:
  - discovery, sync tokens, token invalidation and truncation;
  - missing tombstones and the full reconcile;
  - 412 races, retried creates, and vCard version pinning.
- Replica deletion between runs gives identical query results after refresh. Removing `cache.db`
  never touches the replica.
- Permission denial for remote principals. Exclusion from publication and snapshots.
- Adapter round trips for Full Calendar Remastered notes and VCF Contacts, with loss reports.

## Open questions

These do not block 15.11.1:

- Where events are mostly created (phone, web client, Obsidian, agents). This decides how early
  15.11.5 lands.
- Whether a person note or the vCard leads for contact details. This decides whether OBS.5 or
  15.11.5 comes first for contacts.
- Which single tool owns VTODO for a given setup.
- How much Obsidian mobile matters, which decides how early remote companion views land.
- Whether TaskNotes recurrence should eventually move to the new engine.
