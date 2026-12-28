---
name: graph-exploration
description: Explore backlinks, hubs, paths, and connectivity in the vault graph, and which notes are bound to remote objects (published, imported, mirrored, referenced) with their binding problems.
version: 6
tools:
  - backlinks
  - links
  - graph_path
  - graph_hubs
  - graph_components
  - graph_communities
  - graph_bindings
  - graph_relationships
  - link_suggestions
  - link_suggestion_resolve
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Graph Exploration

## When to Use This Skill

Use this skill when note relationships matter more than raw content matching.

## Recommended Flow

<!-- vulcan:cli -->
- Start with `links` or `backlinks` for one note before jumping to vault-wide analytics.
- Use graph path when the task is about how two notes connect.
- Use hubs, dead ends, or components when the task is about structure across the vault.
- For repeated `graph stats`, `graph hubs`, or `graph path` runs against a large vault that a running daemon hosts, set `VULCAN_ROUTE=auto` (or `--route auto`): the daemon answers from a graph it keeps until the cache changes, after confirming every earlier change is indexed, and prints exactly what a direct run prints.
- Use `graph communities` when the task is about topic clusters, orphan placement, or bridge notes at vault scale.
- Use `suggest links` when a note feels isolated and you need a ranked review queue before creating inferred links.
- Canvases (`.canvas`) are graph nodes: each file node is a `canvas_file_ref` link, so a note's backlinks include the canvases that show it (context names the canvas and its edge labels). Wikilinks and Markdown links inside text nodes are ordinary links from the canvas (context: the canvas name and the node's line). `note links`, `note backlinks`, and `graph path` take a canvas by path or as `Name.canvas` (never by its bare name). Inspect a canvas with `vulcan canvas <canvas>`, `canvas nodes`, `canvas edges`, and `canvas refs`. Under a permission profile a hidden canvas is simply not found and a file a node names that the profile hides reads `missing`, like an absent one; do not report such references as broken to the user without checking with an unrestricted profile. With a daemon, `GET /{id}/canvas` and `GET /{id}/canvas/<path>?view=summary|nodes|edges|refs|validate` return the same reports over REST.
- Excalidraw drawings (`.excalidraw` files and `.excalidraw.md` notes) link through their element links and embedded images as ordinary links, so they show in backlinks too. A `.excalidraw` file is a graph node like a canvas (in hubs and paths, backlink context names the drawing, `graph stats` counts it under `excalidraw_count`) but is not a note, so note listings leave it out; a `.excalidraw.md` drawing is a note. `vulcan canvas list` includes them (`kind: excalidraw`); `vulcan canvas <drawing>` summarizes elements, references, and text, `canvas nodes` lists elements, and `canvas refs` shows which referenced files exist. Search drawing text with `type:excalidraw`. Search hits say which kind they are in `document_type` (`note`, `canvas`, or `excalidraw`); open a canvas or drawing hit with `vulcan canvas <path>`, not `note get`.
- Use `graph bindings` when the question is which notes are published to, imported from, mirrored with, or reference remote objects (Outline, SilverBullet, Git wikis, HedgeDoc, rpg-engine, calendars and contacts). Edges come from `vulcan.bindings`, HedgeSync's `hedgedoc` property, and route state, so notes a route publishes without frontmatter markers show too. Narrow with a route argument, `--note`, `--edge published_to|imported_from|mirrors|references|proxies`, `--origin`, `--issue <code>`, or `--issues`. In queries, `file.bindings` lists a note's edges as of the last `graph bindings` or `doctor` run, so run one of them first when freshness matters.
- Use `graph relationships` when the question is how notes relate by meaning (supersedes, depends on, references) rather than just whether they link. It lists the typed relationships of the vault's `[relationships]` registry: `@type` annotations in wikilink aliases (`[[ADR 1|@supersedes the old one]]`, `origin: alias`) and links in frontmatter properties named after a type (`supersedes: ["[[ADR 1]]"]`, `origin: frontmatter`). Narrow with `--type <key>`, `--note`, `--target`, `--origin`, and summarize with `--group-by type|source|target`. With no registry configured it says so; `vulcan config import wikilink-types` seeds one from Obsidian. `@words` outside the registry (`meet @noon`, e-mail addresses) are ordinary alias text, not relationships. In queries, `file.relationships` lists a note's edges (`type`, `origin`, `target`, `link`), always current.
- Binding issue codes: `multiply-bound` (one remote object held by several notes), `conflicting-binding` (frontmatter and route state disagree), `unbound-remote` (a route maps a note that is gone; `path` is null and `resolved.local_path` names it), `stale-binding`, `pending-conflict` (run `vulcan integration conflicts <route>`), and validation's `unknown-route`, `relation-not-allowed`, `duplicate-binding`, `unknown-binding-key`. Report them to the user; fix authored bindings with `vulcan integration binding add|remove --dry-run`, never by editing route state.
- Combine graph inspection with `query` when topology alone is not enough.
<!-- /vulcan:cli -->
<!-- vulcan:mcp -->
- Start with one note: `note_info` gives its link and backlink counts, and `note_get` its outgoing links in context.
- Use `graph_communities` for topic clusters across the vault, with `orphans: true` for placement hints for unlinked notes and `bridges: true` for notes that connect clusters. It computes without changing anything.
- Use `link_suggestions` when a note feels isolated: a ranked queue of links it could have, optionally for one `note` or one `status`.
- Over MCP, `graph_relationships` (admin tool pack) lists the same typed relationships with the CLI's filters (`type`, `note`, `target`, `origin`, `group_by`); over REST it is `GET /{id}/graph/relationships`. Relationships to or from notes the connection cannot read are left out.
- Use `graph_bindings` (admin tool pack) to list notes' typed edges to remote objects with the same filters as the CLI (`route`, `note`, `edge`, `origin`, `issue`, `issues`); it builds the projection for the call and changes nothing.
- Combine graph tools with `query` when topology alone is not enough.
<!-- /vulcan:mcp -->

## Guardrails

- Avoid traversing the whole graph when a small neighborhood answers the question.
- Graph tools describe resolved note relationships, not arbitrary text mentions.
- If the target note is ambiguous, resolve that first or the graph result will be misleading.
- MCP `link_suggestion_resolve` (accept or reject) requires write authority for the suggestion cache and read authority for both endpoint notes. If either endpoint is outside the connection grant, the suggestion stays unchanged; review the grant instead of retrying with a guessed ID.
- If a direct CLI graph read reports a pending ordinary-write journal, inspect it with `vulcan repair ordinary-write status`; do not bypass the recovery check with a different graph view.

## Example Moves

- Start from a project note and inspect its backlinks before looking for hubs.
- Explain how two concepts connect with `graph path`.
- Find dead-end notes, then filter them to one area of the vault with a query.
- List every note published to Outline, or every binding problem on one route, with `graph bindings`.
- Find which topic cluster an orphaned note belongs to, then suggest a bridge link.
- Discover and review ranked suggested connections for an orphan note, then accept the ones that make sense.
