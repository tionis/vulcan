# Source

Copied verbatim from the worldbuilding spec repository
(`forge.tionis.dev/eric/worldbuilding-model`), `fixtures/vectors/*.json`:
`distance.json` at commit `3643b91` (clarifications C1–C16);
`relative.json` at `1c44b1b` and `calendar.json` and `resolve.json` at
`f950803` (vector set 2 parts 1, 2 and 9: relative values C17–C20, the
cycle calendar C21–C23, the `table` and `era_prefixed` calendars C53–C55);
`compare.json` at `4f0b75d` and `branch.json` at `84dd94b` (part 3:
recurring validity and branches, C24–C26, with a by_branch guard case); `position.json` at `e7f033f`
(part 4: position, C27–C30); `overlay.json` at `e4bac9e` (part 5: overlay
assembly, C31–C35); `space.json` at `1e4db4e` (part 6: embeddings, distance
across frames, path costs, C36–C42); `correlate.json` and `explain.json` at
`f63a19e` (part 7: explain, C43–C47; part 8: correlation chains, audience,
tracks on their own timeline, C48–C52). `spec/algorithms.md` there is
normative: update these files from it, never by hand.
`vulcan-core/tests/wb_vectors.rs` checks `vulcan_core::worldbuilding`
against every case.
