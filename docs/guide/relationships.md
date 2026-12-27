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
reported by `vulcan doctor`.

## Importing Wikilink Types settings

`vulcan config import wikilink-types` reads `.obsidian/plugins/wikilink-types/data.json` into
`[relationships]` (shared config only), keeping each type's key, label, description, and order,
and sets `frontmatter = "mirror"`. Entries with unsafe or repeated keys are reported as skipped,
the later of two repeats as the plugin drops it. When `relationshipTypes` is missing or any entry
is malformed, the plugin uses its 24 default types; the import does the same and says so, with
labels derived from the keys and empty descriptions. Use `--dry-run` to preview.
