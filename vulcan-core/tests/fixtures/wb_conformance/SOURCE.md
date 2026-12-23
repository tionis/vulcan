# Source

Copied verbatim from the worldbuilding spec repository
(`forge.tionis.dev/eric/worldbuilding-model`) at commit `52ee0d3` (tag `pack-v1.1.1`):

- `pack/`: its `pack/_types`, `pack/_schema` and `pack/_worldbuilding`;
- `notes/`, `expect.yaml`, `README.md`: `tests/conformance/`, the shared
  rule-layer conformance set.

Update from the spec repository, never by hand.
`vulcan-core/tests/wb_conformance.rs` checks that `wb check` reports exactly
the expected (code, severity, at) multiset for every note.
