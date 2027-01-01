---
name: refactoring
description: Safely rename aliases, headings, block refs, properties, and tags, move notes, split large heading-structured documents into wiki trees, convert configured folder-note layouts, keep generated folder-note navigation (Waypoint/Landmark tables of contents) current, give bare or untitled web links their page titles (link-title enrichment, as Auto Link Title writes them), localize remote or data images into vault attachments, merge duplicate or trash orphaned attachments, convert image attachments to PNG, JPEG, or WebP, and reconcile typed relationships between `@type` alias annotations and frontmatter. Use when a structural change must preserve resolved links, assets, shared folder-note configuration, or generated navigation.
version: 10
tools:
  - refactor_rename_alias
  - refactor_rename_heading
  - refactor_rename_block_ref
  - refactor_rename_property
  - refactor_merge_tags
  - refactor_split_note
  - refactor_folder_notes
  - move
  - relationships_reconcile
  - link_titles
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Refactoring

## When to Use This Skill

Use this skill for coordinated vault-wide rewrites where link safety matters.

## Recommended Flow

- Start with `--dry-run` whenever the command offers it.
- Use the most specific refactor command available instead of a generic text replacement.
- Prefer link-aware operations like `move` and `rename-*` over raw search-and-replace.
- `move` leaves every link that still reaches its target as written, in the moved note and elsewhere, so moving a note back restores it byte for byte; only links the move breaks are rewritten, in the vault's link resolution style. Do not shorten or normalize the untouched links afterwards.
- In `[silverbullet]` space folders, `move` (and an editor rename) rewrites links in SilverBullet syntax: full space paths or a still-unique bare name for wiki links, relative destinations for Markdown links, with `#header`, `$name`, positions, carets, and aliases kept; links that still reach the page are left as written. Do not convert them to Obsidian-style shortest paths afterwards.
- Use `vulcan refactor split-note <source> --from-level <n> --through-level <n> --dry-run` to preview a large document's generated folder-note tree, source-span ownership, and link rewrites before materializing it.
- Review the split plan's generated paths, duplicate-heading diagnostics, preserved HTML page anchors, inbound rewrites, and asset destinations. Repair unresolved links and ambiguous linked headings before applying the plan.
- Use `vulcan refactor folder-notes --dry-run` before changing folder-note placement or naming. Review every planned move, overwrite or case-insensitive collision, and the resulting shared convention.
- Let the folder-note refactor apply every move and update shared configuration; do not move the files separately and patch config by hand. The conversion's moves land together or not at all.
- Inspect follow-up diagnostics or graph fallout after large rewrites.
- Folder notes with `%% Waypoint %%` or `%% Landmark %%` hold generated tables of contents. Run `vulcan navigation plan` to see which are stale, then `vulcan navigation reconcile --dry-run` and `vulcan navigation reconcile`; never edit the lines between `%% Begin Waypoint %%` and `%% End Waypoint %%` by hand, since reconciliation replaces them.
- To give bare URLs, `[](url)` links, links labeled with their own URL, and leftover Auto Link Title placeholders (`[Fetching Title#a1b2](url)`, `doctor` code `link-title-placeholder`) the titles of their pages, run `vulcan refactor link-titles [query] --dry-run`, review the planned `[Title](url)` rewrites and the failed URLs, then rerun without `--dry-run`. It fetches each distinct URL once under the permission profile's network rules. `--overwrite` also replaces authored link text; narrow it with a query and `--url <prefix>` and confirm with the user first. `[link_titles]` sets exclusions, the title length, concurrency, timeouts, and retries. Over MCP it is `link_titles` (`query`, `overwrite`, `bare_urls`, `autolinks`, `urls`), offered to profiles with network and write access; it previews unless called with `dry_run: false`, and a URL the network rules refuse is reported as failed. Over REST it is `POST /{id}/refactor/link-titles`.
- Typed relationships (`[relationships]`) live in two forms, `@type` annotations in wikilink aliases and frontmatter properties named after the type. When they disagree (doctor's `relationship-drift`), run `vulcan refactor relationships reconcile` to list the disagreements, decide with the user which side is right, then preview `--direction alias-to-frontmatter` or `--direction frontmatter-to-alias` with `--dry-run` before applying. Use `--format wikilink-types` when the user's Obsidian runs the Wikilink Types plugin. Reconciliation only adds; never delete a frontmatter relationship list or strip annotations to make the sides agree unless the user asks, and never hand-edit YAML for it. Over MCP the same workflow is `relationships_reconcile` (`query`, `direction`, `format`); it previews unless called with `dry_run: false`, and needs refactor access to every note it would change. Over REST it is `POST /{id}/refactor/relationships/reconcile`.
- After `move`, `note move`, `refactor folder-notes`, `contact import-vcf`, or an `assets` command that adds or removes files, read the stderr notice listing generated navigation the change made stale, and reconcile it unless `[navigation] on_change = "reconcile"` already did. MCP `note_move` reports the same in its result: `navigation.affected` lists the stale notes and `navigation.reconciled` the ones it already updated (commit those with the move).
- To make notes independent of remote images (clippings, pasted HTML, `data:` images), run `vulcan assets localize [query] --dry-run`, review the listed sources and target folder, then run it without `--dry-run`. Each image is stored once as an attachment and only the references whose file was written are rewritten; check the report's `failed` assets (with error codes) and `diagnostics`, which keep their remote references.
- For duplicate attachments, run `vulcan assets duplicates`, then `vulcan assets dedupe --dry-run` and `vulcan assets dedupe`; it rewrites references to the kept copy before moving the others to `.trash/`. List unreferenced attachments with `vulcan assets orphans`, and move them to `.trash/` with `--trash` only when the user asks for cleanup.

## Guardrails

- Renames (alias, heading, block ref, property), `merge-tags`, `rewrite`, `link-mentions`, `link-titles`, `move`, `folder-notes`, `navigation reconcile`, `relationships reconcile`, and `assets localize` (its note rewrites) are all-or-nothing at any size. A `rewrite_stale` error means a note changed after planning and nothing was written: rerun the command, after checking the edit was intended. A `rewrite_rolled_back` error means a write failed and the notes already written were restored. After a crash, the next scan, move, or refactor rolls the interrupted change back; never repair it by hand, and do not delete `move-journal.json` from the operational state directory. A `refactor move --stdin` batch is one all-or-nothing change too, unless it touches an mdbase record, and so is `split-note` (its generated notes, rewritten backlinks, and trimmed source).
- Generic text replacement is the wrong tool for link-aware edits.
- `split-note` replaces the source by default. Use `--keep-source` only when a separate archival copy is intentional; it requires a non-colliding generated folder note.
- `split-note` preserves asset files in place and rewrites relative Markdown destinations. Do not move or duplicate the companion asset directory separately during the refactor.
- Missing source fragments fail closed. Use `--preserve-missing-fragments` only when the conversion already contains absent page anchors and retaining clearly diagnosed broken links is preferable to blocking the split; the flag does not repair those targets.
- Footnotes and reference-style definitions currently fail closed because their definitions are file-local. Convert them to inline links or keep the affected material within one note before splitting.
- Folder-note conversion is an exact configured-layout migration, not automatic convention detection. Supply explicit `--from-*` values when the effective repository config does not describe the source layout.
- A folder-note dry run must not change notes or configuration. Resolve every preflight conflict before applying it.
- A note move or move preview refuses a pending ordinary-write journal. Inspect it with `vulcan repair ordinary-write status` and recover or explicitly reconcile the interrupted batch before retrying; a move must not rewrite links against partially published files.
- Alias, heading, block-ref, property, and tag refactors likewise refuse a pending ordinary-write journal before planning or changing files, including dry runs. Recover or explicitly reconcile the interrupted batch before retrying the structural edit.
- `split-note` preview and apply also refuse a pending ordinary-write journal before reading source spans or publishing generated notes. Resolve that journal first.
- Folder-note conversion checks for a pending ordinary-write journal before planning paths or shared config changes; each move rechecks through the core move workflow. Recover or explicitly reconcile the batch before previewing or applying a conversion.
- When the user works in an editor with `vulcan lsp`, renames from the editor (rename on a link, a heading, or a block id, or the `vulcan.note.move` command) edit open buffers through the editor, including unsaved text. A CLI `move` or `refactor` rewrites files on disk instead, which an editor holding unsaved changes to an affected note will then conflict with. Suggest the editor rename, or ask the user to save first.
- `navigation reconcile` refuses to write anything while a selected note has malformed markers (an unclosed or unopened region, a nested region, several regions, a trigger sharing a line with text) or is not a folder note. Report or fix those markers deliberately; do not delete marker lines to make it pass.
- `refactor link-titles` leaves code, math, HTML, comments, images, wikilinks, reference definitions, Dataview inline field values, and `[label][]`/`[label]` references untouched, and a failed or untitled URL keeps its links as written: do not hand-write a guessed title for it. A note edited while titles were fetched fails the run with nothing written; rerun it. Network access needs a profile that allows it; the command never runs during scans or doctor.
- `assets localize` downloads only what the permission profile's network grant allows, refuses private addresses and plain HTTP unless `[assets.localize]` in `config.local.toml` allows them, and never overwrites a different file. Pass `--credentials <profile>` only when the user asks for authenticated downloads from a named `[assets.localize.credentials]` profile; never write a token or cookie into the vault or config, only the environment variable that holds it. A profile with a `browser` source reads the person's own browser session and needs the permission profile's `browser_cookies`; use it only when the person asks, run `--dry-run` first (it checks the profile without reading cookies), and never grant `browser_cookies` to make an error go away. Do not edit failed references by hand to point at guessed files.
- `assets convert --to png|jpeg|webp` re-encodes image attachments only when the user asks for a format or size change; narrow it with attachment or folder paths and `--from png,bmp,...` (source formats), and set `--quality` (JPEG only, default 85) only when asked. Images already in the target format are skipped. Run `--dry-run` first and relay its loss diagnostics (`alpha_dropped`, `lossy_reencode`, `animation_lost`, `metadata_stripped`, `bit_depth_reduced`, `larger_output`) before converting. Keep originals (the default) unless the user asks to remove them, then use `--trash-originals`, which moves them to `.trash/`.
- Large refactors should be reviewed before commit, especially when many backlinks change.
- If the task is really metadata cleanup, use `update`, `unset`, or `merge-tags` instead of forcing it through a rewrite.

## Example Moves

- Rename one heading and let inbound heading links update safely.
- Move a note into a new folder while preserving inbound links.
- Split a PDF-derived rulebook at chapter and concept heading levels after reviewing the dry-run tree and asset rewrites.
- Split a PDF-derived rulebook with converter page anchors using `--preserve-missing-fragments` only after the dry run proves that the reported fragments are absent from the source.
- Convert `README.md` folder notes to index notes after reviewing the complete collision-safe move plan.
- Add `%% Waypoint %%` to a folder note and expand it with `vulcan navigation reconcile`.
- Localize the images of a clipped article with `vulcan assets localize 'from notes where file.path starts_with "Clippings/"'` after a dry run.
- Convert a folder of screenshots with `vulcan assets convert Attachments/Screenshots --to webp --from png --dry-run`, relay the losses, then apply it.
- Merge two tags after confirming that the destination tag is the canonical one.
- Title the bare links in a reading list with `vulcan refactor link-titles 'from notes where file.folder = "Reading"' --dry-run`, then apply it.
