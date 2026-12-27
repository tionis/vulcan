# Wikilink Types fixture vault

Wikilink Types 1.0.1 (penfieldlabs/obsidian-wikilink-types `b66f8e67`, AGPL-3.0) annotations and
the frontmatter lists the plugin keeps in sync with them, written by hand for Vulcan's tests (no
upstream files are vendored). Without a `[relationships]` registry Vulcan reads these as ordinary
aliases and link properties; `vulcan config import wikilink-types` turns them into typed
relationships (OBS.4, `docs/guide/relationships.md`).
