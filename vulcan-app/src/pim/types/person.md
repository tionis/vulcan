---
kind: mdbase.type
name: person
version: 2
description: A person the vault keeps notes about. Contacts on a remote address book stay there; `vulcan contact show` finds this note by `email`, then by name. Person notes are contact notes in native keys, so `vulcan contact import-vcf` and `export-vcf` read and write them.
match:
  where:
    type: person
schema:
  dialect: json-schema-2020-12
  value:
    type: object
    required: [type]
    $defs:
      text_or_list:
        anyOf:
          - {type: string}
          - {type: array, items: {type: string}}
      typed_value:
        anyOf:
          - {type: string}
          - type: object
            required: [value]
            properties:
              value: {type: string}
              type: {$ref: '#/$defs/text_or_list'}
              pref: {type: integer, minimum: 1, maximum: 100}
              label: {type: string}
              params: {type: object}
      typed_values:
        anyOf:
          - {$ref: '#/$defs/typed_value'}
          - {type: array, items: {$ref: '#/$defs/typed_value'}}
      date:
        anyOf:
          - type: string
            pattern: '^(([0-9]{4}|--)-?[0-9]{2}-[0-9]{2}|[0-9]{4}-[0-9]{2}-[0-9]{2}T.*)$'
          - type: object
            required: [text]
            properties:
              text: {type: string}
    properties:
      type:
        anyOf:
          - {const: person}
          - {type: array, contains: {const: person}}
      name:
        type: string
        description: Formatted name (vCard FN).
      given_name: {$ref: '#/$defs/text_or_list'}
      family_name: {$ref: '#/$defs/text_or_list'}
      nickname: {$ref: '#/$defs/text_or_list'}
      email:
        $ref: '#/$defs/typed_values'
        description: Email addresses, the first the main one; match calendar attendees and contacts.
      emails:
        type: array
        items: {type: string}
        description: Further addresses; a vCard import moves them under `email`.
      phone: {$ref: '#/$defs/typed_values'}
      url: {$ref: '#/$defs/typed_values'}
      organization: {$ref: '#/$defs/text_or_list'}
      department: {$ref: '#/$defs/text_or_list'}
      title:
        type: string
        description: Job title (vCard TITLE).
      birthday:
        $ref: '#/$defs/date'
        description: YYYY-MM-DD, or --MM-DD without a year.
      anniversary: {$ref: '#/$defs/date'}
      uid:
        type: string
        description: The vCard UID that ties the note to its card.
      aliases:
        type: array
        items: {type: string}
---

Starter type installed by `vulcan calendar types install`. Edit it freely: Vulcan does not overwrite it.

Its keys are the native contact keys of `docs/guide/contacts.md`; others, such as `address`, `avatar` or `vcard`, are allowed too.
