---
kind: mdbase.type
name: person
version: 1
description: A person the vault keeps notes about. Contacts on a remote address book stay there; `vulcan contact show` finds this note by `email`, then by name.
match:
  where:
    type: person
schema:
  dialect: json-schema-2020-12
  value:
    type: object
    required: [type]
    properties:
      type: {const: person}
      title: {type: string}
      email:
        type: string
        description: Main email address; matches calendar attendees and contacts.
      emails:
        type: array
        items: {type: string}
        description: Further addresses.
      phone: {type: string}
      organization: {type: string}
      birthday:
        type: string
        pattern: '^([0-9]{4}|--)-?[0-9]{2}-[0-9]{2}$'
        description: YYYY-MM-DD, or --MM-DD without a year.
      aliases:
        type: array
        items: {type: string}
---

Starter type installed by `vulcan calendar types install`. Edit it freely: Vulcan does not overwrite it.
