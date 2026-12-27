# Typed relationships

A typed relationship is a link with a meaning: this decision *supersedes* that one, this note
*depends on* that library. Vulcan keeps a registry of relationship types and reads the
relationships notes declare with them, in two forms that stay ordinary Markdown:

- a `@type` annotation in a wikilink's alias: `[[ADR 1|@supersedes the first decision]]`;
- a frontmatter property named after the type, listing links: `supersedes: ["[[ADR 1]]"]`.

Both forms come from the Obsidian [Wikilink Types](https://github.com/penfieldlabs/obsidian-wikilink-types)
plugin (reviewed against version 1.0.1), so a vault that uses it works unchanged, with or without
Obsidian. Without a registry, Vulcan reads annotations as alias text and the properties as ordinary
link properties, as it always has.

## The registry

Relationship types live in `[relationships]`, in the order they are written:

```toml
[relationships]
frontmatter = "independent"   # independent | mirror

[[relationships.types]]
key = "supersedes"
label = "Supersedes"
description = "Replaces an earlier note"

[[relationships.types]]
key = "depends_on"
label = "Depends on"
```

- `key` is both the annotation word (`@supersedes`) and the frontmatter property. It holds ASCII
  letters, digits, `_`, and `-`, and may not be a reserved frontmatter key (`aliases`, `tags`,
  `cssclasses`, their singular forms, `position`, `vulcan`). Keys match exactly, case included.
- `label` and `description` are optional and only shown.
- `frontmatter = "mirror"` says the frontmatter properties are expected to list exactly the
  annotated targets, as Wikilink Types keeps them on every save; `independent` (the default) lets
  each form declare relationships on its own.

A local `config.local.toml` that sets `types` replaces the whole registry rather than adding to it.
An entry with an unsafe key, or a key defined twice (compared without case), is ignored and
reported by `vulcan doctor`; the rest of the registry and the configuration still apply.

## Importing Wikilink Types settings

`vulcan config import wikilink-types` reads `.obsidian/plugins/wikilink-types/data.json` into
`[relationships]` (shared config only), keeping each type's key, label, description, and order,
and sets `frontmatter = "mirror"`. Entries with unsafe or repeated keys are reported as skipped,
the later of two repeats as the plugin drops it. When `relationshipTypes` is missing or any entry
is malformed, the plugin uses its 24 default types; the import does the same and says so, with
labels derived from the keys and empty descriptions. Use `--dry-run` to preview.

## Annotations

An annotation is `@` at the start of a wikilink's alias or after whitespace, followed by a key of
ASCII letters, digits, `_`, and `-`, as Wikilink Types reads it. One alias may hold several, and
the rest of the alias is ordinary display text:

```markdown
This [[ADR 1|@supersedes the first decision]] and [[Library|@depends_on @references]] it.
```

Only keys in the registry are relationships, matched exactly. Everything else stays alias text:
`[[Library|meet @noon]]` (no `noon` type), `[[Café|mail ops@example.com]]` (no whitespace before
`@`), `\@supersedes`, and Markdown link text. Links in code and inside `%%` comments are never
relationships. Embeds (`![[photo.png|@depicts]]`) are read like links.

## Frontmatter properties

A frontmatter property named after a registry key declares a relationship to each link it holds,
as a single value or a list, in wikilink or Markdown link form:

```yaml
supersedes:
  - "[[ADR 1]]"
depends_on: "[Library](Library.md)"
```

The property stays an ordinary property: Dataview, Bases, and `vulcan query` read it as before.

## The relationship graph

Relationships are derived from the index and the registry whenever they are read, never stored, so
changing the registry needs no rescan. Each relationship belongs to one link, and the untyped link
graph (`links`, `backlinks`, `graph path`) is unchanged.

```sh
vulcan graph relationships                          # every typed relationship
vulcan graph relationships --type supersedes        # one type
vulcan graph relationships --note "ADR 2" --origin alias
vulcan graph relationships --target Library --group-by type
vulcan --output json graph relationships            # one JSON object per edge
```

Each edge has its `type` and `label`, its `origin` (`alias` or `frontmatter`), the link as written
(`raw_text`), its `target` as written and `target_path` as resolved (null when the link resolves to
nothing), and its `byte_offset` in the source note. Under a permission profile, edges from or to
notes the profile cannot read are left out.

In Dataview queries and Bases formulas, `file.relationships` lists a note's relationships as
objects with `type`, `origin`, `target` (the resolved path, else the target as written), and `link`:

```dataview
LIST WHERE any(map(file.relationships, (r) => r.type = "supersedes"))
```

## Diagnostics

`vulcan doctor` lists relationship problems in its `relationships` section, each with a code:

| Code | Meaning |
|---|---|
| `unsafe-relationship-key` | A registry key that cannot be an annotation word or is a reserved frontmatter key; the entry is ignored. |
| `duplicate-relationship-type` | A key defined twice (compared without case); the later entry is ignored. |
| `conflicting-relationship-definition` | `.obsidian/plugins/wikilink-types/data.json` defines other types than `[relationships]`, so the plugin would keep other frontmatter keys than Vulcan reads. |
| `unknown-relationship-type` | An `@word` that names no registry type, in an alias made only of annotations or beside a known type. `meet @noon` in running text is not reported. |
| `malformed-relationship-annotation` | A lone `@` beside annotations, or an annotation that differs from a type only in case (`@Supersedes`). |
| `relationship-property-mismatch` | A relationship property, or one of its list items, that holds something other than a link. |
| `duplicate-typed-target` | A relationship property listing the same target twice. |
| `unresolved-relationship-target` | A typed link that resolves to no note. |
| `relationship-drift` | With `frontmatter = "mirror"` only: an annotated target missing from the property, or a property entry with no annotated link. |

Doctor only reports. Wikilink Types deletes a registry property that no annotation backs, a
hand-written `references:` list included; Vulcan never does, and reports the drift instead.
