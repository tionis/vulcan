---
kind: mdbase.type
name: map-sl
version: 1
description: "SL form of map: secret or idea facts laid over a map note (spec 3, 8.3). Generated."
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
      x_min:
        type: number
      x_max:
        type: number
      y_min:
        type: number
      y_max:
        type: number
      lat_min:
        type: number
        minimum: -90
        maximum: 90
      lat_max:
        type: number
        minimum: -90
        maximum: 90
      lon_min:
        type: number
        minimum: -180
        maximum: 180
      lon_max:
        type: number
        minimum: -180
        maximum: 180
      frame_kind:
        enum:
          - plane
          - sphere
          - graph
          - custom
      unit:
        $ref: ../_schema/worldbuilding.yaml#/$defs/unit
      y_axis:
        enum:
          - down
          - up
      wrap_x:
        type: boolean
      wrap_y:
        type: boolean
      radius:
        type: number
        exclusiveMinimum: 0
      surface:
        enum:
          - outer
          - inner
      to_scale:
        type: boolean
      travel_rate:
        type: number
        exclusiveMinimum: 0
      travel_rate_unit:
        $ref: ../_schema/worldbuilding.yaml#/$defs/unit
      cost_factor:
        type: number
        exclusiveMinimum: 0
      complete:
        type: boolean
      members:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      edge_cost:
        type: number
        minimum: 0
      edge_cost_unit:
        $ref: ../_schema/worldbuilding.yaml#/$defs/unit
      embedding:
        $ref: ../_schema/worldbuilding.yaml#/$defs/embedding
      custom_kind:
        $ref: ../_schema/worldbuilding.yaml#/$defs/code
      params:
        type: object
      category:
        $ref: ../_schema/worldbuilding.yaml#/$defs/code
      frame:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      image:
        $ref: ../_schema/worldbuilding.yaml#/$defs/reference
      projection:
        enum:
          - equirectangular
          - mercator
      variants:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/variant
      marks:
        type: array
        items:
          $ref: ../_schema/worldbuilding.yaml#/$defs/mark
    dependentRequired:
      edge_cost:
        - edge_cost_unit
      travel_rate:
        - travel_rate_unit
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
      target_type: map
      validate_exists: true
    merged_into:
      target_type: map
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
    frame:
      target_type:
        - frame
        - map
      validate_exists: true
    marks[].place:
      target_type:
        - location
        - npc
        - faction
        - event
      validate_exists: true
    members:
      target_type: any
      validate_exists: true
x-worldbuilding:
  pack: 1.1.0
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
    frame:
      - frame
      - map
    image:
      - attachment
    variants[].image:
      - attachment
    marks[].place:
      - location
      - npc
      - faction
      - event
    members:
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
  existence_default_end: open
  infrastructure: true
  sl_of: map
---
# map-sl

Generated from `map` by `tools/build-pack.mjs`. Same keys as `map`; only `type`, `canon` and `about` are required. Its audience is `audience/gm` or none.
