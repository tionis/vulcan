---
kind: mdbase.type
name: location-sl
version: 1
description: "SL form of location: secret or idea facts laid over a location note (spec 3, 8.3). Generated."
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
      placements:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/placement
      geometry:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/geometry_item
      relations:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/relation
      portrait:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      connections:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/connection_item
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
          - active
          - abandoned
          - ruined
          - sealed
          - lost
      transfer_cost:
        type: number
        minimum: 0
      transfer_cost_unit:
        $ref: ../_schema/worldbuilding.yaml#/$defs/unit
      states:
        type: array
        items:
          type: object
          allOf:
            - $ref: ../_schema/worldbuilding.yaml#/$defs/envelope
          properties:
            status:
              enum:
                - active
                - abandoned
                - ruined
                - sealed
                - lost
            ruler_title:
              type: string
          anyOf:
            - oneOf:
                - required:
                    - status
                - required:
                    - ruler_title
            - required:
                - retracts
            - required:
                - annotates
          unevaluatedProperties: false
    dependentRequired:
      transfer_cost:
        - transfer_cost_unit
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
      target_type: location
      validate_exists: true
    merged_into:
      target_type: location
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
    placements[].frame:
      target_type:
        - frame
        - map
      validate_exists: true
    placements[].within:
      target_type:
        - location
        - npc
        - faction
      validate_exists: true
    placements[].by:
      target_type:
        - source
        - npc
        - faction
      validate_exists: true
    placements[].cites:
      target_type: any
      validate_exists: true
    geometry[].frame:
      target_type:
        - frame
        - map
      validate_exists: true
    geometry[].by:
      target_type:
        - source
        - npc
        - faction
      validate_exists: true
    geometry[].cites:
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
    connections[].destination:
      target_type:
        - location
        - frame
        - map
      validate_exists: true
    campaigns[]:
      target_type: campaign
      validate_exists: true
x-worldbuilding:
  pack: 1.2.1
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
    placements[].frame:
      - frame
      - map
    placements[].within:
      - location
      - npc
      - faction
    placements[].by:
      - source
      - npc
      - faction
    placements[].cites:
      - source
      - session
      - any
    geometry[].frame:
      - frame
      - map
    geometry[].by:
      - source
      - npc
      - faction
    geometry[].cites:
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
    portrait:
      - attachment
    connections[].destination:
      - location
      - frame
      - map
    campaigns[]:
      - campaign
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
    - ruler_title
  existence_default_end: open
  infrastructure: false
  sl_of: location
---
# location-sl

Generated from `location` by `tools/build-pack.mjs`. Same keys as `location`; only `type`, `canon` and `about` are required. Its audience is `audience/gm` or none.
