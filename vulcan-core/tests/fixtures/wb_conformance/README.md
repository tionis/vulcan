# Rule-layer conformance set

Small vault notes in the wikilink form and, in [`expect.yaml`](expect.yaml), the exact diagnostics
the rule layer ([spec/diagnostics.md](../../spec/diagnostics.md)) reports for each of them. Both
validators, `@worldbuilding/core` and Vulcan's `wb check`, must report exactly these, no more and no
fewer: the set is where they are held to agree.

## Layout

- `notes/`: the notes, loaded as one collection with the type pack. A note's name is its file's
  basename. Most notes are named after the code they test (`time-from-after-to.md`); the support
  notes with lore names (`Welt`, `Weltzeit`, `Erde`, `Erstzeit`, `Karte`, `Gilde`, `Held`,
  `Geheimort`, ...) give them a universe, a default timeline with an era and a branch, a plane
  frame, and link targets. A cycle needs every note of it, so `zyklus-a`/`zyklus-b`, `ort-a`/`ort-b`,
  `rahmen-a`/`rahmen-b`, `fusion-a`/`fusion-b` and `ableitung-a`/`ableitung-b` each carry the code.
  `Askia.png` is an attachment (for `name.duplicate`), `a/Doppel.md` and `b/Doppel.md` share a name.
- `expect.yaml`: every note's path relative to `notes/` and its diagnostics as
  `{code, severity, at}`. A clean note has `[]`; a note missing from the file is a test failure,
  so a new note needs an entry.

## Comparison

Per note, the diagnostics are compared as a multiset of `(code, severity, at)`. The order of the
diagnostics, messages, labels and related ids are not compared.

`at` is the item path in Vulcan's textual form: keys joined by `.`, list indexes in brackets
(`placements[1].within`, `params.ebenen.0`), omitted (or empty) for a whole-note code such as
`name.duplicate`, `pack.newer` or `shape.tooDeep`. Indexes are always the raw position in the
stored list, nulls included. Core's paths may name a list item by its unique `key`
(`['placements', {key: 'p1'}, 'within']`); the core test turns each `{key}` step back into the index
of the item with that key in the note's frontmatter before comparing (`textPath` in
[`tools/conformance.mjs`](../../tools/conformance.mjs)). So the notes need not avoid keyed items,
and expectations never use keys.

Notes without `id` are drafts (core keys them by their file). Name rules run: core builds its index
with `names` (the name host's mode) and passes the non-Markdown files of `notes/` as `others`.

## What is covered

Every rule-layer code of diagnostics.md that the rule layer reports over a vault, at least one note
each, plus the shape-layer codes `schema_enum`, `link_not_found`, `link_ambiguous` and
`type_not_found`, the draft downgrade of `key.required` (`key-required-idea.md`), a wikilink with a
shown text (`Faehre.md`), a relation stored under an inverse kind name (`relation-inverse-kind.md`,
clean), ties stored under the inverse name that the inverse and functional checks must read as
forward ties (`Mutter.md`/`Tochter.md`: `relation.inverseDisagrees`; `Thronfolger.md` storing
`rules` into `relation-functional-inverse.md`: `relation.functionalConflict`), the reverse tie of an asymmetric kind (`Anna.md`/`Bert.md`: `child_of`
each other, undated, `relation.inverseDisagrees`; `employed_by` each other in different years, clean), a location with status `lost` (clean), and a player note citing its own SL note
(`Spieler-Subjekt.md`: `audience.linkRule` only, not also `overlay.direction`).

Not covered:

- `slot.conflict`: reported by `explain`, not the rule layer.
- `props.forward`: only in the interchange form (a `$id` naming no entity); the set is in the
  wikilink form.
- `link_invalid`: the pack's schemas constrain every link path, so a non-reference value there is a
  `schema_*` error first; core's unit test reaches it with a loose test pack only.
- The history layer (Vulcan only) and the interchange and plan codes.

## Running

- Core: `packages/core/test/conformance.test.mjs` (part of `npm test` there).
  `WB_CONFORMANCE_DUMP=1` prints core's diagnostics in the format of `expect.yaml`.
- Vulcan: `WB_CONFORMANCE_VULCAN=1 npm test` in `packages/core` also runs
  `vulcan --root <vault> --output json wb check` on a temporary vault (`pack/_types`, `_schema`,
  `_worldbuilding`, the notes, an `mdbase.yaml`) and compares the same way. `runVulcan()` in
  `tools/conformance.mjs` does the run; `tools/test-pack.mjs` will call it once CI's pinned Vulcan
  has the newest structural codes.
