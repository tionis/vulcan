---
kind: mdbase.type
name: decision
version: 1
schema:
  dialect: json-schema-2020-12
  value:
    type: object
    required: [status]
    properties:
      status: {type: string, enum: [proposed, accepted, superseded]}
collection:
  links:
    supersedes[]: {target_type: decision, validate_exists: true}
---

# Decision type
