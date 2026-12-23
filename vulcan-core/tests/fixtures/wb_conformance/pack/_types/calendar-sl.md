---
kind: mdbase.type
name: calendar-sl
version: 1
description: "SL form of calendar: secret or idea facts laid over a calendar note (spec 3, 8.3). Generated."
schema:
  dialect: json-schema-2020-12
  value:
    type: object
    properties:
      id:
        $ref: ../_schema/worldbuilding.yaml#/$defs/uuid7
      canon:
        enum:
          - idea
          - personal
          - table
      universe:
        $ref: ../_schema/worldbuilding.yaml#/$defs/code
      continuity:
        $ref: ../_schema/worldbuilding.yaml#/$defs/codes
      name:
        type: string
      aliases:
        type: array
        items:
          type: string
      tags:
        type: array
        items:
          type: string
      world:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      timeline:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      eras:
        $ref: ../_schema/worldbuilding.yaml#/$defs/codes
      time_display:
        type: string
      summary:
        type: string
      stage:
        enum:
          - sketch
          - draft
          - ready
          - canonical
      about:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      former_ids:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/uuid7
      merged_into:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      cites:
        $ref: ../_schema/worldbuilding.yaml#/$defs/references
      schema:
        type: integer
        minimum: 1
      type:
        type: string
      status:
        enum:
          - current
          - superseded
      valid_from:
        $ref: ../_schema/worldbuilding.yaml#/$defs/time_start
      valid_to:
        $ref: ../_schema/worldbuilding.yaml#/$defs/time_value
    allOf:
      - $ref: ../_schema/worldbuilding.yaml#/$defs/calendar_rules
collection:
  display:
    name_field: name
  links:
    world:
      target_type: location
      validate_exists: true
    timeline:
      target_type: timeline
      validate_exists: true
    about:
      target_type: calendar
      validate_exists: true
    merged_into:
      target_type: calendar
      validate_exists: true
    cites:
      target_type: any
      validate_exists: true
x-worldbuilding:
  pack: 1.0.1
  required:
    - canon
    - about
  links:
    world:
      - location
    timeline:
      - timeline
    about:
      - $subject
    merged_into:
      - $self
    cites:
      - source
      - session
      - any
  gm_only: []
  overlay:
    merge:
      name: replace
      portrait: replace
      time_display: replace
      summary: replace
      species: replace
      floruit: replace
      aliases: union
      cites: union
      tags: ignore
      canon: ignore
      id: ignore
      stage: ignore
      schema: ignore
      about: ignore
  infrastructure: true
  sl_of: calendar
---
# calendar-sl

Generated from `calendar` by `tools/build-pack.mjs`. Same keys as `calendar`; only `type`, `canon` and `about` are required. Its audience is `audience/gm` or none.
