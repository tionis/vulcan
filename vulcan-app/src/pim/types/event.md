---
kind: mdbase.type
name: event
version: 1
description: An event the vault owns. Events on a remote calendar stay there; link to them with a `reference` binding (`vulcan integration binding add`) instead of copying them.
match:
  where:
    type: event
schema:
  dialect: json-schema-2020-12
  value:
    type: object
    required: [type, title, date]
    properties:
      type: {const: event}
      title: {type: string, minLength: 1}
      date:
        type: string
        format: date
        description: The day it happens (the first day, for a series).
      start:
        type: string
        description: Start as a local date-time (YYYY-MM-DDTHH:MM:SS); omit for an all-day event.
      end:
        type: string
        description: End, like `start`; for an all-day event, the last day (YYYY-MM-DD).
      timezone:
        type: string
        description: IANA zone of `start` and `end`; default the vault's.
      location: {type: string}
      organizer:
        type: string
        description: A `[[Person]]` link, a name, or an address.
      attendees:
        type: array
        items: {type: string}
        description: '`[[Person]]` links, names, or addresses.'
      rrule:
        type: string
        pattern: '^FREQ=(DAILY|WEEKLY|MONTHLY|YEARLY)(;[A-Z]+=[A-Za-z0-9,+-]+)*$'
        description: A simple RFC 5545 RRULE. Vault-owned series have no overrides; give a changed occurrence its own event note.
      exdates:
        type: array
        items: {type: string, format: date}
        description: Days the series skips (YYYY-MM-DD).
      status:
        enum: [confirmed, tentative, cancelled]
---

Starter type installed by `vulcan calendar types install`. Edit it freely: Vulcan does not overwrite it.
