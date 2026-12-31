# Source

Copied verbatim from the worldbuilding spec repository
(`forge.tionis.dev/eric/worldbuilding-model`), `fixtures/vectors/*.json`:
`distance.json` at commit `3643b91` (clarifications C1–C16);
`relative.json`, `calendar.json`, `compare.json` and
`branch.json` at `a2d8846`, `overlay.json` at `50bdd82` (with C68's prepared
view option) (vector set 2 parts 1, 2, 3, 5
and 9: relative values C17–C20, the cycle calendar C21–C23, recurring
validity and branches C24–C26 with a by_branch guard case, overlay assembly
C31–C35, the `table` and `era_prefixed` calendars C53–C55, and invalid input
C56–C60); `position.json` at `dc3cb7c` (part 4: position, C27–C30, with C79's events without an end);
`space.json` at `f785ecf` (C72–C73 `shape` cases; part 6: embeddings, distance across frames, path
costs, C36–C42); `correlate.json` at `f63a19e` and `explain.json` at
`dc3cb7c` (part 7: explain, C43–C47, C75 and C79, with C67's empty item; part 8:
correlation chains, audience, tracks on their own timeline, C48–C52); `resolve.json` at `d19e546` and `view.json` at `4b4803b` (the
parts above plus the era-cycle cases, C61; the ops under a view and their
closures, C62–C64, and C80: an item on a branch line closes at that line's end, checked by `vulcan-core/tests/wb_view_vectors.rs`), 
`refs.json` at `c7421ec` (the same ops over one collection in each reference
form; the interchange forms go through `props_to_frontmatter` first), and
`order.json` at `8bffcca` (vector set 3: order chains through notes,
A.3.4, C65–C66). `spec/algorithms.md` there is normative: update these
files from it, never by hand.
`vulcan-core/tests/wb_vectors.rs` checks `vulcan_core::worldbuilding`
against every case.
