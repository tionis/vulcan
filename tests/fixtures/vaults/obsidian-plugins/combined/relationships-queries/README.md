# Typed relationships plus Dataview, Bases, and mdbase

OBS.10 combined fixture, written by hand. The Wikilink Types registry defines `supersedes` and
`depends_on`. The vault is an mdbase collection whose `decision` type declares `supersedes[]`
as a link field, so the same property is a typed relationship, a validated mdbase link, a Dataview
field, and a Bases column. `ADR 2` mirrors its annotation in frontmatter; `ADR 3` has only the
alias annotation, so reconciling into frontmatter writes an mdbase record.
