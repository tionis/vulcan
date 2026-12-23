---
kind: mdbase.type
name: session-sl
version: 1
description: "SL form of session: secret or idea facts laid over a session note (spec 3, 8.3). Generated."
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
      span:
        $ref: ../_schema/worldbuilding.yaml#/$defs/span
      proper_timeline:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      relations:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/relation
      campaign:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      perspective:
        enum:
          - gm
          - shared
          - player
      number:
        type: integer
        minimum: 0
      arc:
        $ref: ../_schema/worldbuilding.yaml#/$defs/code
      date:
        type: string
        format: date
      author:
        anyOf:
          - type: string
          - type: array
            items:
              type: string
      participants:
        type: array
        items:
          type: string
      kind:
        const: log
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
      target_type: session
      validate_exists: true
    merged_into:
      target_type: session
      validate_exists: true
    cites:
      target_type: any
      validate_exists: true
    proper_timeline:
      target_type: timeline
      validate_exists: true
    span.claims[].by:
      target_type:
        - source
        - npc
        - faction
      validate_exists: true
    span.claims[].cites:
      target_type: any
      validate_exists: true
    relations[].target:
      target_type: any
      validate_exists: true
    relations[].by:
      target_type:
        - source
        - npc
        - faction
      validate_exists: true
    relations[].cites:
      target_type: any
      validate_exists: true
    campaign:
      target_type: campaign
      validate_exists: true
x-worldbuilding:
  pack: 1.0.0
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
    proper_timeline:
      - timeline
    span.claims[].by:
      - source
      - npc
      - faction
    span.claims[].cites:
      - source
      - session
      - any
    relations[].target:
      - $relation_kind
    relations[].by:
      - source
      - npc
      - faction
    relations[].cites:
      - source
      - session
      - any
    campaign:
      - campaign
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
  infrastructure: false
  sl_of: session
---
# session-sl

Generated from `session` by `tools/build-pack.mjs`. Same keys as `session`; only `type`, `canon` and `about` are required. Its audience is `audience/gm` or none.
