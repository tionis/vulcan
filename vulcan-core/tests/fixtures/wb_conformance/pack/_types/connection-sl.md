---
kind: mdbase.type
name: connection-sl
version: 1
description: "SL form of connection: secret or idea facts laid over a connection note (spec 3, 8.3). Generated."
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
      names:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/name_item
      span:
        $ref: ../_schema/worldbuilding.yaml#/$defs/span
      proper_timeline:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      gm_status:
        enum:
          - prepared
          - triggered
          - done
      gm_disposition:
        type: string
      campaigns:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      plot_hooks:
        type: array
        items:
          type: string
      status:
        enum:
          - open
          - closed
          - unstable
      origin:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      destination:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      category:
        $ref: ../_schema/worldbuilding.yaml#/$defs/connection_category
      direction:
        enum:
          - both
          - forward
          - either
      cost:
        type: number
        minimum: 0
      cost_unit:
        $ref: ../_schema/worldbuilding.yaml#/$defs/unit
      cost_approx:
        type: boolean
      requires:
        type: array
        items:
          type: string
      stance:
        enum:
          - truth
          - claim
          - variant
      by:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      states:
        type: array
        items:
          type: object
          allOf:
            - $ref: ../_schema/worldbuilding.yaml#/$defs/envelope
          properties:
            status:
              enum:
                - open
                - closed
                - unstable
          anyOf:
            - oneOf:
                - required:
                    - status
            - required:
                - retracts
            - required:
                - annotates
          unevaluatedProperties: false
    dependentRequired:
      cost:
        - cost_unit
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
      target_type: connection
      validate_exists: true
    merged_into:
      target_type: connection
      validate_exists: true
    cites:
      target_type: any
      validate_exists: true
    names[].by:
      target_type:
        - source
        - npc
        - faction
      validate_exists: true
    names[].cites:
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
    campaigns[]:
      target_type: campaign
      validate_exists: true
    origin:
      target_type:
        - location
        - frame
        - map
      validate_exists: true
    destination:
      target_type:
        - location
        - frame
        - map
      validate_exists: true
    by:
      target_type:
        - source
        - npc
        - faction
      validate_exists: true
x-worldbuilding:
  pack: 1.1.1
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
    names[].by:
      - source
      - npc
      - faction
    names[].cites:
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
    campaigns[]:
      - campaign
    origin:
      - location
      - frame
      - map
    destination:
      - location
      - frame
      - map
    by:
      - source
      - npc
      - faction
  gm_only:
    - gm_status
    - gm_disposition
    - campaigns
    - plot_hooks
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
  temporal:
    - status
  existence_default_end: open
  infrastructure: false
  sl_of: connection
---
# connection-sl

Generated from `connection` by `tools/build-pack.mjs`. Same keys as `connection`; only `type`, `canon` and `about` are required. Its audience is `audience/gm` or none.
