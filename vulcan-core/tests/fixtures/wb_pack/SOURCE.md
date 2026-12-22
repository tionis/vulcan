# Source

Copied verbatim from the worldbuilding spec repository
(`forge.tionis.dev/eric/worldbuilding-model`) at commit `1c44b1b` (pack
1.0.0-draft.2, with the cycle calendar keys), and `notes/ok/Mondkalender.md`
at `3824491` (`days_per_year: 365`), and `notes/ok/ERA-60.md` and
`notes/ok/Zeitlinie.md` at `89fc40e`, and `_types/location.md`,
`_types/location-sl.md` and `_worldbuilding/vocabularies.yaml` at `26590a8`
(the location status `lost`):

- `_types/`, `_schema/`, `_worldbuilding/`: the type pack (`pack/`);
- `notes/ok/`, `notes/bad/`, `expect.yaml`: `tests/pack/`;
- `notes/pilot/`: `tests/pilot-chronicles/notes/`.

Update from the spec repository, never by hand. `vulcan-core/tests/wb_check.rs`
runs the rule layer over them.
