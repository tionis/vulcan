# Outline publishing

Vulcan can package a selected Markdown hierarchy for Outline, create or manage its target collection, publish it, pull a collection or subtree into a contained vault namespace, and compose pull/push into a named conflict-aware route. The Markdown vault remains the inspectable hub; synchronization is never implicit last-writer-wins.

## First-class Outline routes

A route makes a collaboration wiki repeatable by persisting its local root, remote subtree, direction, authority, exact document bindings, removal policy, work limits, and interval. It reuses the named `[publish.outline.profiles.<name>]` profile for the endpoint, collection, credentials, outgoing selection, and rendering transforms:

```toml
[publish.outline.profiles.players]
base_url = "https://outline.example.com"
collection_id = "00000000-0000-0000-0000-000000000000"
collection_title = "Players Wiki"
query = 'from notes where file.path starts_with "Players/Campaign/"'
token_env = "OUTLINE_API_TOKEN"

[integrations.routes.players]
connector = "outline"
profile = "players"
direction = "mirror" # pull | push | mirror
authority = "review" # local | remote | review
local_root = "Players/Campaign"
remote_roots = ["outline-root-document-id"] # omit for the complete collection
max_depth = 4
excluded_documents = ["private-outline-subtree-id"]
document_bindings = { "existing-outline-id" = "Players/Campaign/Setting.md" }
apply_remote_moves = true
missing_policy = "archive" # retain | archive
missing_archive = "Archive/Outline"
stale_attachment_policy = "retain"
max_documents = 5000
max_runtime_seconds = 900 # stop before the next change after this long
max_changes = 200 # refuse a live run that would change more than this
depends_on = [] # routes that must run first, e.g. ["pull-logs"]
# webhook_secret_env = "OUTLINE_WEBHOOK_SECRET" # daemon starts the route on signed webhooks
# webhook_debounce_seconds = 10 # wait for quiet before a webhook-triggered run
schedule = "every 15m" # also @hourly, @daily, @weekly, every Nh, every Nd
```

Validate and operate it directly, without a daemon:

```sh
vulcan integration list
vulcan integration show players
vulcan integration validate players
OUTLINE_API_TOKEN=... vulcan integration plan players
OUTLINE_API_TOKEN=... vulcan integration run players --interactive
vulcan integration status players
vulcan integration bindings players

# A cron/systemd timer can invoke this frequently; only due routes run.
OUTLINE_API_TOKEN=... vulcan integration run --scheduled
```

`review` pulls first and stops on unresolved local/remote drift before pushing. `remote` pulls with reviewed remote-overwrite authority, then publishes the successfully materialized canonical vault state. `local` publishes first with managed-conflict overwrite authority, then pulls remote-only documents. A live route holds a route lock and writes running/completed/failed checkpoints under `.vulcan/integrations/routes/`; an interrupted run remains visible in `status`. `plan` and `run --dry-run` do not create route locks or state.

Route validation rejects missing profile fields, unsafe/internal paths, invalid selectors and limits, duplicate exact paths, overlapping local pull ownership, overlapping remote scope, and shared push state. Retain is the default removal policy. Route configuration deliberately offers recoverable archive policy but not unattended permanent deletion.

To associate an existing local note with an existing Outline document without rewriting either side:

```sh
OUTLINE_API_TOKEN=... vulcan integration bind players \
  <outline-document-id> Players/Campaign/Setting.md --dry-run
OUTLINE_API_TOKEN=... vulcan integration bind players \
  <outline-document-id> Players/Campaign/Setting.md
vulcan integration unbind players <outline-document-id> --dry-run
vulcan integration unbind players <outline-document-id>
```

Binding uses the immutable Outline ID and records a three-way baseline in durable pull state. Unbinding deletes neither document. `document_bindings` supplies deterministic ID-to-path overrides for route planning; adopt an already divergent local file explicitly before the first local-authority push.

## Outline ZIP export

```sh
vulcan export outline-zip \
  --collection-title "Wiki" \
  --path wiki.zip \
  --block-reference-policy annotated-text \
  --excluded-target-policy annotated-text

vulcan --output json export outline-zip \
  --collection-title "Wiki" \
  --path wiki.zip \
  --dry-run

# Reuse the same selection and rendering contract as API publication:
vulcan export outline-zip --profile wiki --path wiki.zip
```

As with every query-based export command, omitting both the positional query and `--query-json` selects the full vault (`from notes`). Pass either form when you want a filtered export.

`--profile <name>` instead resolves `[publish.outline.profiles.<name>]` and reuses exactly one configured `query`, `query_json`, or additive `selection`, plus `collection_title`, `content_transforms`, `link_transform`, `block_reference_policy`, `excluded_target_policy`, and `remove_toc`. The ZIP `--path` remains an invocation-local destination. ZIP export does not read or require `base_url`, `collection_id`, `token_env`, retry, timeout, or pagination fields, so an archive-only profile may omit all API settings. Profile mode conflicts with every direct selection, transform, title, TOC, and link-policy flag; define the complete rendering contract in one place rather than partially overriding it. API publication reports `projections` with source paths and rendered content hashes, allowing automation and tests to compare its selected projection directly with the ZIP plan.

The archive layout follows Outline 1.9.x Markdown exports. An Outline document with children is represented by a Markdown file and a sibling directory with the same name:

```text
Wiki/
  Projects.md
  Projects/
    Child.md
```

Vulcan converts the single convention configured for the repository into that layout. Runtime and export planning do not auto-detect conventions:

```toml
[folder_notes]
placement = "inside"       # inside | outside
name = "{{folder_name}}"   # exact stem/template: index, README, readme, ...
```

This represents `Projects/Projects.md`. Use `name = "index"`, `"README"`, or `"readme"` for those inside-folder forms. Use `placement = "outside"` with `name = "{{folder_name}}"` for `Projects.md` beside `Projects/`. Matching is exact and case-sensitive. When an included hierarchy level has no selected configured folder note, Vulcan emits one warning for that folder and adds a minimal export-only placeholder (`# Folder name`) so Outline can preserve the hierarchy. The source vault is not changed. `vulcan config import folder-notes` can import the Obsidian Folder Notes plugin setting during setup.

The exporter uses the publication query and content-transform pipeline, then applies the shared Outline compatibility pass. YAML frontmatter is stripped from the published body, Obsidian callouts are converted to Outline `:::info`, `:::tip`, `:::success`, or `:::warning` fences, and resolved note and attachment references become Markdown links suitable for Outline import. Pass `--remove-toc` to also strip Obsidian-style lists made entirely of current-note heading links. The transformed content is reparsed before packaging, so removed metadata and sections cannot retain links or copy otherwise-unused assets. Referenced attachments are copied below a deterministic `uploads/<source-path-hash>/` path. The source vault is never modified.

Planning fails on duplicate folder notes, unsafe or case-insensitive archive collisions, unresolved internal links, links to excluded notes, and missing attachments. Obsidian block-reference targets use `--block-reference-policy error|plain-text|annotated-text|custom`: the backward-compatible `error` default fails closed, `plain-text` preserves only the visible label, and `annotated-text` preserves the label plus the authored destination in an inline-code annotation such as ``remote label (`Target#^block`)``. Query-selected partial exports use the parallel `--excluded-target-policy error|plain-text|annotated-text|custom` option. Its strict default rejects links to notes outside the selection; `annotated-text` avoids publishing a broken cross-collection link while retaining the excluded destination. Embeds retain their intent with a leading `!` in the annotation. `custom` invokes the trusted transform described below. All policies handle Markdown links and wikilinks, produce located diagnostics, and transform only exported content. Missing hierarchy parents are non-fatal warnings backed by generated placeholder documents. `--dry-run` writes no archive and includes the complete deterministic plan and diagnostics in JSON output. Existing output archives are never overwritten.

### Custom link transforms

Both unsupported block references and links outside a partial selection can use one vault-local JavaScript callback:

```sh
vulcan trust add
vulcan export outline-zip \
  'from notes where file.path starts_with "Projects/"' \
  --collection-title Wiki \
  --path wiki.zip \
  --block-reference-policy custom \
  --excluded-target-policy custom \
  --link-transform .vulcan/transforms/outline-links.js
```

The script defines a synchronous global `transform_link(link)` function and returns exactly one `replacement` string:

```js
function transform_link(link) {
  const target = link.is_embed ? "!" + link.authored_target : link.authored_target;
  return {
    replacement: link.label + " (`" + target + "`)"
  };
}
```

The input contains `reason` (`block_reference` or `excluded_target`), `source_path`, `raw_text`, `link_kind`, `is_embed`, `display_text`, `label`, `authored_target`, `resolved_target`, `target_heading`, `target_block`, `line`, `column`, and `byte_offset`. The replacement is inserted as Markdown without additional escaping, allowing annotations, external links, footnotes, or other intentional fallbacks.

Custom transforms require explicit vault trust and a vault-relative `.js` path. They run in a pure QuickJS context with no vault, filesystem, network, shell, plugin, or tool APIs. Wall-clock time and randomness are rejected, asynchronous returns are rejected, each invocation has a 100 ms CPU limit, and the replacement is capped at 64 KiB. The global JavaScript memory and stack settings still apply. A compilation error stops planning; a per-link error becomes a located `transform_failure` diagnostic and prevents export or publication. JSON dry-run and publication reports include the transform path and BLAKE3 content hash, so the exact executable input is auditable. The source vault is never modified.

### ZIP limitations

- Compatibility is based on Outline 1.9.x's upstream `ExportDocumentTreeTask` and `ExportMarkdownZipTask` sibling-file layout and filename encoding.
- Obsidian note embeds become normal Markdown links because Outline has no equivalent transclusion in imported Markdown.
- Block-reference targets are rejected by default. Use `--block-reference-policy annotated-text` to preserve labels and authored targets, or `plain-text` for labels only. Heading targets on supported links remain URL fragments.
- Links to notes outside a partial export are rejected by default. Use `--excluded-target-policy annotated-text` to retain each visible label and authored destination without emitting a broken link, or `plain-text` for labels only.
- Custom link transforms are deliberately limited to link fallback rendering. General publication content transforms remain declarative stripping, metadata filtering, and ordered replacements so audience-safety rules stay inspectable without executing code.
- Generated folder placeholders contain only a heading and exist only in the ZIP or remote Outline collection. Add a real note matching `[folder_notes]` when the hierarchy needs authored landing-page content.

## API publishing

Configure a named target in shared `.vulcan/config.toml`:

```toml
[publish.outline.profiles.wiki]
base_url = "https://outline.example.com"
collection_id = "00000000-0000-0000-0000-000000000000"
collection_title = "Wiki"
query = "from notes"
token_env = "OUTLINE_API_TOKEN"
timeout_seconds = 30
max_retries = 3
page_size = 100
remove_toc = false
block_reference_policy = "error" # error | plain-text | annotated-text | custom
excluded_target_policy = "error" # error | plain-text | annotated-text | custom | redact
# link_transform = ".vulcan/transforms/outline-links.js" # required by either custom policy
```

By default a note's vault path becomes its place in the collection, so a profile selecting `Worlds/Chronicles/` publishes the wrapper documents `Worlds` and `Chronicles` above the notes. `local_roots` maps folders to the top of the collection instead:

```toml
[publish.outline.profiles.shadowrun]
query = 'from notes where file.path matches "^(Worlds|Systems)/Shadowrun/"'
local_roots = ["Worlds/Shadowrun", "Systems/Shadowrun"]
```

`Worlds/Shadowrun/Seattle.md` becomes the top-level document `Seattle`, and `Worlds/Shadowrun/Orte/Redmond.md` the child `Redmond` of `Orte`'s folder note. A selected note under no root is a blocking diagnostic, as are two notes from different roots that map to the same document. Links between notes are unaffected. The ZIP export of the profile uses the same roots.

A document's title is the note's filename, or its `title` property when it has one, so a structural folder note such as `Campaigns.md` can publish as "Kampagnen". The archive path in a ZIP export still follows the filename.

A link to a note outside the publication that an integration route pulls from the same collection (for example a session log players write in Outline) links to that document instead of following `excluded_target_policy`. The route's pull state says which notes it pulled; on a device or CI clone without that state, the route's `document_bindings` still count. Links to notes the bound permission profile cannot read are still redacted, and embeds of such notes are still dropped.

For a new wiki, omit `collection_id` and opt in to provisioning:

```toml
[publish.outline.profiles.players]
base_url = "https://outline.example.com"
collection_title = "Players Wiki"
auto_create_collection = true
query = 'from notes where file.path starts_with "Players/"'
token_env = "OUTLINE_API_TOKEN"
```

The first live publication creates the collection, stores the returned UUID as `collection_id` in shared `.vulcan/config.toml`, and continues with normal reconciliation. `--create-collection` enables the same behavior for one invocation. Provisioning is deliberately unavailable during publish `--dry-run`, because there is no remote collection to inspect; preview it with `outline collections create ... --dry-run`, then perform a live create or publication. A pre-existing exact-name collection stops automatic creation and reports its UUID for explicit `bind`, avoiding unsafe title-based adoption or accidental duplicates. Vulcan compares collection UUIDs before and after an uncertain create response so a uniquely identifiable completed request can be recovered without creating a second collection. Existing durable publication state prevents automatic replacement, and any config-write failure reports the created collection UUID for explicit recovery.

### Collection discovery and management

An Outline publication profile may contain only `base_url` and `token_env` while it is being used to discover collections. The utility surface exposes collection names and immutable UUIDs and supports the non-destructive lifecycle operations used during setup:

```sh
OUTLINE_API_TOKEN=... vulcan outline collections list wiki
OUTLINE_API_TOKEN=... vulcan --output json outline collections list wiki
OUTLINE_API_TOKEN=... vulcan outline collections show wiki <collection-uuid>

# Creation binds the returned UUID to the selected profile by default.
OUTLINE_API_TOKEN=... vulcan outline collections create wiki "Players Wiki" --dry-run
OUTLINE_API_TOKEN=... vulcan outline collections create wiki "Players Wiki"
# Create without changing the profile, or bind an existing collection explicitly.
OUTLINE_API_TOKEN=... vulcan outline collections create wiki "Scratch" --no-bind-profile
OUTLINE_API_TOKEN=... vulcan outline collections bind wiki <collection-uuid> --dry-run
OUTLINE_API_TOKEN=... vulcan outline collections bind wiki <collection-uuid>

OUTLINE_API_TOKEN=... vulcan outline collections update wiki <collection-uuid> \
  --name "Players Wiki" --description "Shared campaign lore" \
  --permission read-write --sharing=true
OUTLINE_API_TOKEN=... vulcan outline collections archive wiki <collection-uuid> --dry-run
OUTLINE_API_TOKEN=... vulcan outline collections restore wiki <collection-uuid>
```

Create accepts `--description`, `--icon`, `--collection-color`, `--permission read|read-write|admin`, and `--sharing`. Update accepts the same mutable fields, plus `--clear-description`, `--clear-icon`, `--clear-color`, and `--clear-permission`. A create refuses to replace an existing profile UUID unless `--replace-profile-collection` is supplied and no durable publication state belongs to the profile. Archive is recoverable and refuses a UUID still referenced by any effective profile unless `--allow-bound` is explicit. Permanent collection deletion is not exposed.

The token value is not a valid profile field. Put it in the named environment variable; device-specific non-secret overrides such as `base_url` or `token_env` may go in ignored `.vulcan/config.local.toml`. Then preview and apply:

```sh
OUTLINE_API_TOKEN=... vulcan --output json publish outline wiki --dry-run
OUTLINE_API_TOKEN=... vulcan --output json publish outline wiki
# After reviewing a conflict plan, restore selected local projections:
OUTLINE_API_TOKEN=... vulcan --output json publish outline wiki \
  --overwrite-conflict Home.md \
  --overwrite-conflict Projects/Plan.md
# Or explicitly restore every reported managed conflict:
OUTLINE_API_TOKEN=... vulcan --output json publish outline wiki --overwrite-conflicts
OUTLINE_API_TOKEN=... vulcan publish outline wiki --interactive
# Explicitly reuse selected documents previously pulled by this profile:
OUTLINE_API_TOKEN=... vulcan publish outline wiki --adopt-pulled --dry-run
OUTLINE_API_TOKEN=... vulcan publish outline wiki --adopt-pulled
```

The profile must select exactly one of `query`, `query_json`, or the shared additive `selection` plan. A selection plan may union query clauses and bounded or recursive graph traversals from multiple seeds; its global exclusions and permission boundaries stop traversal. The profile may also contain the same ordered `[[publish.outline.profiles.wiki.content_transforms]]` rules used by export profiles. Set `remove_toc = true` to enable the optional heading-link TOC cleanup. Set either link policy to `annotated-text` to preserve visible labels and authored destinations, or `plain-text` when labels alone are sufficient. Set a policy to `custom` and configure `link_transform` to use the same callback contract as ZIP export. Publishing uses the same folder-note, callout/frontmatter compatibility, resolved-link, attachment, collision, excluded-target validation, and pure transform runtime as ZIP export. Generated folder-placeholder and fallback warnings are printed in human output and included in the JSON publish report's `diagnostics` array; custom-transform path/hash provenance is also included. Unlike ZIP-relative links, direct API publication rewrites links between managed documents to `/doc/<remote-id>` targets after durable mappings are known.

Vulcan uses Outline's documented collection, document, and attachment POST APIs. Collection and document listing are paginated and reject changing, duplicate, or incomplete snapshots. Requests have bounded timeouts and retries; `429 Too Many Requests` responses honor Outline's `Retry-After` delay (including fractional seconds) before consuming a retry, while transient transport and server failures use bounded exponential backoff. Credentials and response bodies that appear credential-bearing are not included in errors. Attachment uploads support Outline's returned POST-form and PUT upload modes, resolve relative upload targets used by self-hosted instances, and authenticate `/api/files.create` only when it is on the configured Outline origin. The API token is never attached to an external object-storage upload target. See Outline's [official API documentation](https://docs.getoutline.com/s/guide/doc/api-1rEIXDfLF6) and [OpenAPI specification](https://github.com/outline/openapi/blob/main/spec3.yml).

### Mapping and reconciliation

Durable mappings are stored in `.vulcan/publish/outline/<profile>.sqlite`, outside the rebuildable SQLite cache. Each document is one row; every checkpoint runs under an exclusive lock and rewrites only the rows it changed in one fully synchronous transaction, so a publication's cost does not grow with the number of already-mapped documents. A store's remote document IDs are unique by constraint. State from earlier versions (`<profile>.json`) is imported on the next publish and kept as `<profile>.json.migrated`. Each entry records Vulcan's own source identity, current source path and cache document ID, remote document ID and parent, the submitted local title/content hash, the title/content hash/parent returned by Outline after a successful mutation, and attachment IDs, URLs, owners, and hashes. Keeping the local projection and observed remote representation separate accounts for Outline's Markdown normalization while preserving remote-drift detection.

Automatically allocated document UUIDs are scoped by publication profile and collection, so selecting one local note through multiple profiles does not claim a document created for another collection. Create state is saved as pending before the API mutation and finalized only after a `documents.info` readback confirms the returned server ID, active collection membership, and parent. Explicit pull adoption remains the only automatic route to an existing ID and validates the same ownership boundary. If legacy or interrupted state points into another collection or at an archived/deleted document, Vulcan can prove that the ID never represented an established document in the configured target and plans a fresh create without requiring manual mapping edits. A missing ID that cannot be proven foreign remains a conflict.

Cache document IDs are hints, not durable synchronization identity. Vulcan first matches an existing cache ID (which preserves ordinary indexed moves), then the last path, then a unique prior content hash. Ambiguous recovery fails safe by planning a create/archive pair rather than claiming the wrong remote document.

Reconciliation creates parents before children, updates changed Markdown, moves changed parents, uploads changed attachments, and archives managed documents whose local source is no longer selected. It never permanently deletes documents and never changes remote documents absent from the mapping state. State is saved after each successful remote operation, and new documents use a preselected UUID so an interrupted create can be looked up and adopted on retry.

Large publications build in-memory indexes for durable identities, source paths, planned actions, document destinations, and attachment destinations once per run. Link rewriting then scales with links actually present in each document instead of comparing every selected document with every other selected document. Network behavior remains conservative: reconciliation still obtains the paginated collection view needed for remote-drift detection.

Before any mutation, Vulcan obtains the current managed documents through the paginated collection listing and compares their title, body, and parent with the last representation observed from Outline and the desired local projection. It does not issue a second `documents.info` request for every listed document, and it sends `documents.update` only for a planned content/title overwrite or when newly uploaded attachment URLs change rendered Markdown. A remote change to the title, body, or parent is a conflict only when it differs from the desired result for that field: a change that already equals what is being published (for example a move from an interrupted run) is accepted, and only the fields that still differ are updated. When a move's reply cannot be read, Vulcan reads the document back and records the move if it was applied. Conflicts stop the entire mutation pass by default; with `--output json` the report (with its `conflicts` count) is the only output and the exit code is 1. Each conflict action includes a typed conflict kind, whether the remote object is missing, changed content/title/parent dimensions, and base/local/remote hashes, titles, and parent IDs. Content itself is not copied into reports.

Mapping files created by older Vulcan versions do not contain an observed-remote snapshot. Vulcan deliberately retains the conservative old baseline instead of silently trusting current remote content, because that content could include a genuine remote edit. If an upgrade therefore reports normalization-only conflicts for otherwise unchanged documents, review the dry-run and authorize those documents once with selective `--overwrite-conflict` flags (or `--overwrite-conflicts` only after reviewing every item). The successful publication records Outline's normalized representation, so later unchanged publications remain idempotent.

After reviewing the conflict plan, repeat `--overwrite-conflict <source-path>` to authorize only the named managed conflicts. Any remaining conflict still stops the entire mutation pass, so a selective live run cannot partially mutate the collection by accident. Use `--overwrite-conflicts` only when every reported managed conflict should be replaced by the canonical local projection. These controls update or move remotely edited managed documents, recreate missing managed documents that still have a local source, archive remotely edited managed documents removed from the selection, and adopt already-missing removed documents. They never touch unmanaged remote documents. JSON plans report the number of `overwritten_conflicts`. Both controls work with `--dry-run`, which performs remote reads only and creates neither locks nor mapping directories.

Publication mappings are device-local state in `.vulcan/`, which Git does not track. A device or clone without them would plan a create for every note it published before. So a new document is never created next to an unmanaged document that has the same title under the same parent; it is reported as an `unmanaged_remote_duplicate` conflict naming the existing document, and children of such a document are matched under it. Adopt the existing documents instead, or name the path with `--overwrite-conflict` to create a second document deliberately.

To adopt them, review `vulcan publish outline <profile> --adopt-unmanaged --dry-run` and then run it live. Each selected note without a mapping takes over the one active, unmanaged document with its title under the place it would be created, and children follow their adopted parents. A note with two candidates is not adopted and stays a conflict. The remote document's current state becomes the baseline, so the plan updates it where the vault's rendering differs (including whitespace Outline normalizes). The adoption is recorded only by a live run. Reports list `adopted_unmanaged_documents` (human output: `adopt` rows).

Adoption restores identities, not everything else in the missing state. Which Outline attachment holds which vault file is recorded nowhere else, so adoption downloads the attachments each adopted document references and reuses the one whose content matches a vault file the note links to; the `adopt` row says how many. A vault file that matches none (changed since, or never uploaded) is uploaded as usual. Links to documents a pull route pulled resolve only where that route's state exists, or where the route lists the document in its `document_bindings`; other such links are redacted. Review the dry run for both before publishing from a device that never published this profile. When the notes came from a pull, `--adopt-pulled` is the better choice.

For human terminal use, `--interactive` displays each conflict's path, kind, and changed local/remote dimensions and asks whether the canonical local version may overwrite it. `all` approves the current and remaining conflicts; `no`, Enter, EOF, or quit cancels without mutation. After approval Vulcan fetches and plans the collection again before applying, so changes made while the prompt was open are not overwritten from a stale plan. Interactive mode is intentionally unavailable with `--dry-run`, structured output, redirected input, or the non-interactive overwrite flags.

Human output reports selection, compatibility preparation, and phase totals on stderr. On stdout, a dry run starts by saying so, then names the audience, lists every planned change in a table (`create`, `update`, `move`, `archive`, `upload`, `adopt`; renames show as `renamed "old" -> "new"`), describes each conflict with what changed on each side and the exact `--overwrite-conflict` or `--adopt-unmanaged` command, and ends with a one-sentence summary such as `Dry run: would create 1 and update 3; 93 unchanged.` Unchanged documents, action reasons, and the notes an audience hides are listed with global `--verbose`. Long reconciliation, upload, update, and archival phases update a single counter and percentage in place on a terminal; redirected output receives a bounded checkpoint every 25 items. `--quiet` suppresses progress, `--output markdown` renders the table as Markdown, and JSON output remains clean for automation.

### API publisher limitations

- Publishing is one-way. It does not ingest Outline changes, webhooks, or the separate Outline-to-Git backup/audit trail.
- A simultaneous note move and content edit after a complete cache rebuild cannot always be identified without a source marker. Vulcan intentionally does not mutate frontmatter; if cache ID, old path, and prior hash all differ, it treats the file as a new source.
- Replacing a changed attachment uploads a new Outline attachment and rewrites managed document links. Old, now-unreferenced attachment objects are left for Outline's own cleanup because the public API has no archive operation for attachments.
- Compatibility targets Outline 1.9.x and the current official API. Validate against a staging collection before upgrading across a major Outline release.

## Publishing from several devices or CI

Publication mappings live in `.vulcan/publish/outline/`, which Git does not track, so by default only the device that published a profile knows which Outline document each note is. Another device, or a fresh clone in a CI job, would otherwise plan to create everything again. The duplicate guard stops that, and `--adopt-unmanaged` repairs it, but neither restores the baselines that make remote edits detectable. Two profile settings make publication portable:

```toml
[publish.outline.profiles.players]
base_url = "https://outline.example.com"
collection_id = "…"
token_env = "OUTLINE_API_TOKEN"
query = 'from notes where file.path starts_with "Players/"'
permissions = "player"
shared_bindings = true
owner_device = "ci"
```

`shared_bindings = true` keeps a committable copy of the profile's mappings in `.vulcan/bindings/outline/<profile>.json`. It holds no secrets: note paths, Outline document and attachment IDs and URLs, titles, and content hashes, sorted by note path so diffs stay readable. Every run loads it before planning, replacing the device's mappings, so a device publishes exactly the documents the last publisher recorded, with the same baselines: an edit made in Outline is still reported as drift rather than overwritten. A live run rewrites the file afterwards when its mappings changed, and the report says so (`shared_bindings.written`; human output: `Wrote shared bindings to …; commit it`). Commit it with the change that caused it. Creates and archives an interrupted run left unfinished stay device-local: while a device has any, it resumes from its own state and does not load the file (`shared_bindings.not_loaded_reason`). An older copy of the file, after a revert for example, only makes remote changes look like drift or unmanaged duplicates, which stop the run; it never overwrites them.

New vaults' `.vulcan/.gitignore` tracks `.vulcan/bindings/`. In an older vault add `!bindings/` and `!bindings/**` to it; until then a run that writes the file warns that Git ignores it.

`owner_device` names the one publisher, as it does for integration routes: a device ID from `vulcan device show`, or a runner name. A process with `VULCAN_RUNNER` set is that runner instead of its device, which suits CI jobs, where no persistent device identity exists. Everywhere else a live publish refuses, naming the owner; dry runs work on every device. Keep both settings, the profile, and its permission profile in the shared `.vulcan/config.toml`, so every clone sees the same publication; the profile names only the token's environment variable, never the token.

### Publishing from CI

With the settings above, a CI job publishes on whatever event you choose (a tag, a push to a branch, a manual dispatch) and commits the bindings file back. The job needs the Outline token as a secret, `VULCAN_RUNNER` set to the profile's `owner_device`, and write access to the repository. A fresh clone indexes itself on the first command. A GitHub Actions workflow that publishes on tags named `publish-*` or a push to the `published` branch:

```yaml
# .github/workflows/outline.yml
name: Publish to Outline
on:
  push:
    tags: ["publish-*"]
    branches: [published]
  workflow_dispatch:
concurrency:
  group: outline-publish        # one publisher at a time
  cancel-in-progress: false
permissions:
  contents: write
jobs:
  publish:
    runs-on: ubuntu-latest
    env:
      VULCAN_RUNNER: ci
      OUTLINE_API_TOKEN: ${{ secrets.OUTLINE_API_TOKEN }}
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - name: Install Vulcan
        run: |
          curl -fsSL https://raw.githubusercontent.com/tionis/vulcan/v0.4.0/scripts/install.sh |
            sh -s -- --version 0.4.0
          echo "$HOME/.local/bin" >> "$GITHUB_PATH"
      - name: Publish
        run: vulcan publish outline players
      - name: Commit the shared bindings
        run: |
          bindings=.vulcan/bindings/outline/players.json
          git diff --quiet -- "$bindings" && git ls-files --error-unmatch "$bindings" >/dev/null 2>&1 && exit 0
          cp "$bindings" "$RUNNER_TEMP/bindings.json"
          git fetch origin main
          git checkout -f -B main origin/main
          mkdir -p "$(dirname "$bindings")"
          cp "$RUNNER_TEMP/bindings.json" "$bindings"
          git config user.name "Outline publisher"
          git config user.email "outline-publisher@users.noreply.github.com"
          git add "$bindings"
          git commit -m "Record Outline bindings [skip ci]"
          git push origin main
```

The last step commits to `main` whichever commit was published: CI is the only writer of the file, so its copy is always the current one. If a conflict stops the run, the job fails and nothing in Outline changed; review it with `vulcan publish outline players --dry-run` on any device, resolve it there with `--overwrite-conflict` by temporarily running as the runner (`VULCAN_RUNNER=ci`), or in Outline, then rerun the job. For Forgejo Actions, put the same workflow in `.forgejo/workflows/outline.yml`, use `runs-on:` with a label your runners offer (such as `docker`), `uses: https://code.forgejo.org/actions/checkout@v4`, and make sure the job's token may push (or check out with a deploy key).

To start CI publishing for a profile that a device already published, enable `shared_bindings` on that device, run one live publish there (with nothing to change it only writes the file), commit the file, and then set `owner_device` to the runner. Starting from no state at all, run `--adopt-unmanaged` once from the runner instead.

Pull routes share their state the same way. Set `shared_bindings = true` on the route (`[integrations.routes.<name>]`), and a live pull keeps a committable copy of its mappings in `.vulcan/bindings/outline-pull/<route>.json`: note and attachment paths, Outline document IDs and attachment URLs, titles, revisions, and content hashes, but no document bodies. Every run of the route loads it before planning, so another device or a CI runner continues where the route's last runner stopped instead of treating the pulled notes as collisions, and a publish on a device without the route's state still links to every note the route pulled. Without the file, those links resolve only for documents listed in the route's `document_bindings`; CI redacts the rest. Conflicts are detected the same everywhere, but writing conflict markers needs the diff3 base, which stays device-local: a device that took the route over from the file keeps the local note or overwrites it until it has pulled the document itself. Give the route an `owner_device` as well, so one device or runner pulls at a time.

Attachment uploads are shared like documents.

## Audience-safe publication

One vault can mix audiences: private notes, GM secrets, notes players may read, and adult content. Publishing a subset safely should not depend on one query being right. Bind the publication to a [permission profile](sandbox.md) that describes its audience, and the publication runs as that audience:

```toml
# The audience: what players may read. Tags select it, so the rules hold
# wherever a note lives.
[permissions.profiles.player]
read = { allow = ["tag:audience/players"], deny = ["tag:rating/explicit", "tag:audience/gm"] }
write = "none"

# The publication gate: what a note must satisfy to be published as this
# audience. `doctor` checks the same rules vault-wide.
[permissions.profiles.player.publication]
require_tags = ["audience/players"]                # any of them (or a nested tag below one)
forbid_tags = ["rating/explicit", "audience/gm"]
forbid_callouts = ["gm", "sl", "secret"]           # callout types, case-insensitive
forbid_comments = true                             # Obsidian %%comments%%
embeds_within_selection = true                     # no embeds of notes outside the publication
links_within_selection = false                     # set to refuse notes whose links would be redacted
# Notes these queries match are never published; a refusal gives the reason.
# The query DSL has no `or`: give one query per alternative.
forbid_queries = [
  { query = 'from notes where canon = "idea"', reason = "ideas are not canon yet" },
  'from notes where type matches "-sl$"',          # without a reason the refusal names the query
]

[publish.outline.profiles.players]
base_url = "https://outline.example.com"
collection_id = "00000000-0000-0000-0000-000000000000"
query = 'from notes where file.path starts_with "Worlds/Chronicles/"'
token_env = "OUTLINE_API_TOKEN"
permissions = "player"
# excluded_target_policy defaults to "redact" when `permissions` is set.
# excluded_target_placeholder = ""   # text that replaces a redacted link
# excluded_target_keep_alias = false # keep `[[Target|alias]]` aliases
```

`permissions` is accepted on Outline profiles, export profiles (Markdown, JSON, and ZIP formats), and integration routes. A route's `permissions` must agree with its Outline profile's.

### What the bound profile governs

- **Selection.** The query's notes are intersected with what the profile can read. Notes the query selects but the profile hides are left out and listed as `hidden_by_permissions`; they are never published.
- **Links.** A link to a note the profile cannot read is redacted: neither the target's title nor its path is published. The link becomes `excluded_target_placeholder` (empty by default, so the sentence reads on without a visible gap), or its explicit alias when `excluded_target_keep_alias = true`. The alias is dropped by default because an alias can name a secret too. A link to a note the profile can read but the query left out follows `excluded_target_policy`, which defaults to `redact` when a profile is bound. Links never become URLs of remote documents outside the publication.
- **Embeds.** An embed of a note outside the publication is dropped, never transcluded or turned into text.
- **Evaluated content.** Dataview, Tasks, and Bases results (in exports with `evaluate = true`) are computed as the profile, so rows it cannot read are absent and never counted.
- **Backlinks and metadata.** Backlinks, outgoing links, tags, and properties in export metadata are derived from the redacted notes and the profile's readable set.
- **Attachments.** An attachment follows the notes that reference it: only attachments referenced by published notes are published, unless a `folder:` or `note:` deny in the profile matches them. Tag rules cannot apply to files without tags, so a tag-scoped profile does not hide referenced images, and nothing unreferenced is ever exported.

`--permissions` may narrow a bound profile but never widen it. A wider selection, such as `unrestricted` or a scheduled job's ceiling, runs as the bound profile; a profile whose read rules neither lie within the bound profile's nor contain them is refused. Profiles with a `policy_hook` cannot be bound, since a hook's decisions cannot be proved for every published surface. Reports name the profile used: `permissions` in JSON, an `Audience: permission profile <name>, bound to this publication.` line in human output, including in `--dry-run`. Human output counts the notes the profile hides; `-v` lists them, and JSON lists them as `hidden_by_permissions`.

### The publication gate

Before anything is planned, written, or sent, the gate refreshes the index and reads every selected note as it is on disk, so edits from Obsidian, file sync, or pulled commits are checked even though they never passed `on_note_write` or `on_pre_commit`. It checks the profile's `publication` rules and runs the blocking `on_pre_publish` plugin hook, whose event carries `target`, `profile`, `permissions`, `dry_run`, and the selected `notes`.

With any violation the run is refused, nothing is mutated, and every offending note is listed with its reason; `--dry-run` reports the same violations. `vulcan publish outline <profile> --skip-violations` instead leaves the violating notes out of this run and reports them under `gate.skipped`; their existing remote documents are kept, not archived. A note that was published before and has since become unreadable by the profile (its tag changed, or it gained `rating/explicit`) leaves the selection, so its remote document is archived (recoverably), as for any note removed from a publication.

For Outline targets the gate also refuses raw links to documents under the profile's `base_url` (`https://outline.example.com/doc/...`): link the note instead, so the link is resolved and redacted as the audience requires.

`vulcan doctor` reports the same rules under `audience` for every profile that declares them: for a profile with `require_tags`, the notes carrying one of those tags (readable or not, so an explicit note that also carries an audience tag shows up); otherwise the notes it can read; plus the notes any publication bound to the profile selects. Untagged or GM notes are not judged by the players' rules. `doctor --fail-on-issues` fails while any audience issue remains.

`forbid_queries` refuses notes by their properties rather than their tags: each query runs over the whole vault, and every selected note it matches is a `forbidden_query` violation whose message is the rule's `reason` (or the query itself). Such notes are refused, not silently dropped, so `--skip-violations` is what leaves them out of a run.

Keep one audience per note. Vulcan does not strip GM sections out of player notes; write the GM half as its own note and let `forbid_callouts` and `forbid_comments` catch leftovers.

### Outline pull into the vault

The focused inbound command reuses an Outline profile's endpoint, token environment variable, collection ID, timeout, retry, and pagination settings. The destination is always explicit and contained in the vault:

```sh
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --dry-run
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --interactive
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --conflict-markers
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --overwrite-conflicts
vulcan pull outline wiki --into Imported/Outline --conflict-operation status
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --conflict-operation continue
vulcan pull outline wiki --into Imported/Outline --conflict-operation abort --dry-run
vulcan pull outline wiki --into Imported/Outline --conflict-operation abort
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --archive-missing Archive/Outline
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --delete-missing --confirm-delete-count 2
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --root-document <remote-id> --max-depth 2
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --exclude-document <private-root-id>
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --max-documents 2500
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --archive-stale-attachments Archive/OutlineAssets
OUTLINE_API_TOKEN=... vulcan pull outline wiki --into Imported/Outline --delete-stale-attachments --confirm-stale-attachment-delete-count 3
```

Outline documents carry no frontmatter, so a pulled note keeps the frontmatter it has locally: tags such as an audience tag, and any other properties added after the pull, survive every later pull, including overwrites of reviewed conflicts and the remote-authority route's automatic ones. A route's `pull_properties` gives notes it pulls for the first time a starting frontmatter:

```toml
[integrations.routes.session-logs]
profile = "shadowrun"
direction = "pull"
authority = "remote"
local_root = "Worlds/Shadowrun/ACAB/Sitzungsprotokolle"
remote_roots = ["<outline-document-id>"]
pull_properties = { tags = ["audience/players"], canon = "table", kind = "log" }
```

A route's notes are placed from its remote roots, not from the top of the collection: with `local_root = "Worlds/Shadowrun/Chasin' the Wind"` and the Sitzungsprotokolle document as its remote root, the root becomes `Chasin' the Wind/Sitzungsprotokolle.md` (beside its folder, as an outside folder note) and its children `Chasin' the Wind/Sitzungsprotokolle/<title>.md`, without the remote ancestors above the root.

A push profile can share the collection by leaving that subtree out of its selection, for example with an additive selection plan's `exclusions.query`. It never changes documents outside its own mapping.

When the subtree was pulled before by another profile (an initial import), let the route continue from that pull instead of treating the notes as unmanaged collisions:

```sh
vulcan integration adopt-pull session-logs --from import_shadowrun --adopt-map moved.txt --dry-run
vulcan integration adopt-pull session-logs --from import_shadowrun --adopt-map moved.txt
```

It takes over the import's bindings for documents in the route's scope (its `remote_roots` subtrees and its `document_bindings`) whose notes lie under the route's `local_root` (with `--adopt-map` giving the current paths of notes moved since), keeping the last pulled revision as the base, so edits made locally since then show as local changes: a local-only change is kept even by a remote-authority route, and a change on both sides is a conflict, which a remote-authority route resolves in Outline's favour. Do not run the import profile again afterwards.

A note has one owner: a publish refuses, naming the notes, when its profile selects a note that a pull or mirror route of the same collection binds. Leave such notes out of the push selection or out of the route.

A `create` action has no `remote_document_id` yet: `requested_remote_document_id` is the ID Vulcan asks Outline to use (which keeps a retried create idempotent), and Outline may assign another. Documents placed under a new document likewise have no `desired_parent_remote_id` until it exists. Each publish action in the JSON output carries the document's planned `title`, and `remote_title` when the document's current title in Outline differs, so applying the action renames it. Human output shows those renames in the action table even without `--verbose`.

Integration commands refuse to run while the configuration they depend on has problems (a parse failure, or a diagnostic about `integrations`, `publish`, `permissions`, or `folder_notes`) and name the diagnostics; problems in unrelated sections do not block them.

The initial pull maps the collection hierarchy to `Parent.md` plus `Parent/Child.md`, rejects unsafe paths and orphaned parents, converts supported Outline callout fences to Obsidian callouts, and rewrites links to other pulled `/doc/<remote-id>` documents as wikilinks. Case-, Unicode-normalization-, and truncation-equivalent sibling names receive deterministic remote-ID-derived suffixes; generated components also avoid Windows reserved names and byte/path overflows. Inline, angle-bracket, balanced-parenthesis, and reference-style Markdown destinations are parsed through the Markdown event stream; code spans and fences are not mistaken for links. Referenced `/api/attachments.redirect` assets are authenticated against the configured Outline origin, downloaded with a 25 MiB per-file limit, written under deterministic `<destination>/_attachments/` paths, and rewritten to relative Markdown links. Dry-run and live reports include structured diagnostics when raw HTML or unsupported directives are preserved verbatim, or when an attachment destination cannot be safely rewritten. Durable state lives under `.vulcan/integrations/outline-pull/`: focused commands use `<profile>.sqlite`, while named routes use `<route>.sqlite` so disjoint routes can safely reuse one API profile. The store records connector identity, one row per mapping with hashes and revision metadata, and the operation journal with one row per pending action, while verified content-addressed files under `sources/` retain exact remote and diff3-base bodies. Loading state reads only the mapping rows; a base body is read, and checked against its recorded hash, only when a conflicted document is merged with diff3 markers. Each checkpoint rewrites only the rows and snapshots of documents it changed, in one locked, fully synchronous transaction outside `cache.db`, and local paths are unique by constraint. State from earlier versions (`<profile>.json`) is imported on the next locked pull and kept as `<profile>.json.migrated`; changing a binding to another server fails closed instead of silently reusing identities.

Pulls default to a 10,000-document and 256 MiB cumulative-Markdown ceiling, configurable with `--max-documents` and `--max-content-bytes`. Attachment defaults are 10,000 references, 25 MiB per download, and 1 GiB downloaded per invocation; tune them with `--max-attachments`, `--max-attachment-bytes`, and `--max-total-attachment-bytes`. API JSON bodies are independently capped at 64 MiB before parsing. Limits fail before mutation whenever the required size is knowable; a cumulative download overflow leaves the interruption journal available for inspection/retry. Outline's offset pagination does not provide a true collection snapshot cursor, so Vulcan verifies that the advertised total remains stable, rejects duplicate documents, and requires the final item count to match. It also validates required Markdown document fields, collection membership, complete acyclic hierarchy, and consistent collection-wide `revision`/`updatedAt` metadata coverage. Live pulls list the collection a second time immediately before the first mutation and require an identical ID-sorted snapshot. JSON reports expose this as `remote_capabilities`, including whether the pre-apply re-list occurred; retry when either listing or conformance check reports collection drift.

Outline does not expose a stable server-semver endpoint as part of the documented RPC contract, so Vulcan does not infer compatibility from an unreliable version string. The connector instead targets the documented Markdown document API contract and fails closed on malformed success envelopes, missing bodies, unsupported hierarchy, inconsistent optional provenance fields, or pre-apply snapshot drift. Validate a staging collection before major Outline upgrades, especially when the official API contract changes.

A live pull holds Vulcan's shared vault write lock across its fresh plan, filesystem mutations, and final incremental scan. Before writing, it persists a stable operation ID and the pending action set; each successfully completed action updates the mapping and journal together. An interruption, cooperative cancellation, attachment error, or scan error leaves the journal in place, and the next live pull reports `resumed_operation = true`, reuses the operation ID, and reconciles the remaining fresh plan. Human output reports remote listing, planning, document application, attachment downloads, and scanning on stderr; `--quiet` suppresses it and structured stdout remains clean. Stdout lists the planned or applied changes in a table (unchanged and out-of-scope documents only with `--verbose`), Outline warnings, and a summary such as `Pulled: updated 2; 5 unchanged.`, followed by notes kept although Outline no longer has them and, when a run resumed or stopped on conflicts, its operation ID. Ordinary mutation-triggered auto-commit remains opt-in and suppressible with `--no-commit`.

Local-only edits are preserved when Outline has not changed. If both sides changed, the default is a mutation-free conflict. `--overwrite-conflicts` chooses the current Outline projection for every conflict. `--conflict-markers` runs Git's line-oriented three-way merge against the durable base: non-overlapping local and Outline changes are combined automatically and reported as `auto_merged`, while only overlapping hunks receive `LOCAL`, `BASE`, and `OUTLINE` markers. Repeating the pull reconstructs the local side of existing Vulcan diff3 markers instead of nesting them. `--interactive` chooses overwrite or merge per path and re-plans before applying; a resolved marker file that exactly matches the current Outline projection is adopted on the next default pull. Existing unmanaged local files are never claimed unless their content already matches the planned Outline document or the user explicitly resolves the collision.

Conflict-marker lifecycle operations are explicit. `--conflict-operation status` scans managed files and reports complete or malformed Vulcan marker blocks without contacting Outline or requiring a token. After resolving every file, `--conflict-operation continue` refuses to contact or apply Outline while any marker artifact remains, then performs a normal freshly planned pull. `--conflict-operation abort` restores the `LOCAL` side of every complete diff3 block under the vault lock; it validates and authorizes the whole set before writing, rejects malformed markers, supports `--dry-run`, incrementally rescans, and participates in opt-in auto-commit. The operation journal is reported separately because a successful marker-writing pull can correctly finish its journal while leaving human reconciliation work behind.

A managed note that disappears locally while its Outline document still exists is a conflict, not an unchanged result. The default preserves the deletion without changing durable state; a reviewed overwrite restores the remote projection. Interactive mode offers marker choices only for text conflicts with an existing local file. Missing-note and attachment conflicts offer overwrite or cancellation because binary absence/drift cannot be represented by Markdown diff3 markers. JSON actions expose `conflict_markers_available` so non-interactive clients can present the same valid choices.

Existing remote bindings keep stable local paths by default. `--apply-remote-moves` instead maps current Outline titles and parents to destination paths, preflights each move through Vulcan's link-aware refactoring workflow, and reports source, destination, and rewritten backlink files. Occupied destinations fail closed. A remote-only hierarchy change can move a locally edited note without replacing its content; simultaneous remote body and local content changes remain a conflict.

Documents missing from the complete configured remote collection remain local by default. `--archive-missing <vault-directory>` moves each missing managed note to a deterministic recoverable path, rewrites resolvable backlinks, and clears its active mapping so a later remote return materializes normally. `--delete-missing` permanently removes the managed note and its mapped attachments only when `--confirm-delete-count` exactly matches the fresh live plan. `--interactive` offers retain, archive under `<destination>/_removed`, or delete per missing document; those per-item delete choices supply the confirmation. Unmanaged files are never included.

When an Outline document stops referencing a previously materialized attachment, Vulcan keeps both the local file and its durable mapping by default and reports `stale_attachment`; it does not silently turn the file into an unmanaged orphan. `--archive-stale-attachments <vault-directory>` moves each stale managed asset to a deterministic recoverable path and removes its active attachment binding. `--delete-stale-attachments` permanently removes only stale managed assets and requires `--confirm-stale-attachment-delete-count` to exactly match the fresh live plan. Reports separate `stale_attachments`, `archived_stale_attachments`, and `deleted_stale_attachments`.

For a partial collection pull, repeat `--root-document <remote-id>` to select the union of one or more remote subtrees. Add `--max-depth <n>` to bound descendants (`0` means the roots only), and repeat `--exclude-document <remote-id>` to cut out named subtrees. Selectors use durable Outline document IDs rather than mutable titles. Vulcan still enumerates the complete configured collection before planning: active managed documents outside the selector are reported as `out_of_scope` and are never passed to retain/archive/delete handling. Existing mappings outside the scope remain available for link translation, but their files and state are not changed.

Pull and publication remain separate reviewed operations, but `publish outline --adopt-pulled` provides explicit identity continuity between them. It considers only pulled paths selected by the publication profile, verifies that each remote document still matches the content hash, title, parent, and collection recorded by the last successful pull, and rejects duplicate ownership. Successful adoption reuses remote document identities and attachment URLs instead of creating duplicates; local edits made after the pull are then planned as normal publication updates. Always review adoption with `--dry-run`; JSON reports expose `adopted_pull_bindings`.

Adoption matches pulled documents by path. When the pulled notes were moved after the pull (`vulcan move` does not update pull state), give their current paths with `--adopt-map <file>`: a JSON object `{"<remote-document-id>": "<path>"}` or lines of `<remote-document-id> <path>` (`#` comments allowed). Every remote ID must be bound by the pull state and every path may appear once, so a typo fails instead of creating a duplicate. When the notes were pulled by a different Outline profile for the same collection, name it with `--adopt-pulled-from <pull-profile>`. A dry run reports how many bindings it would adopt; compare that count with the number of pulled documents before the first live publication. Once adopted, a mapping follows later moves on its own.

A push profile only ever changes the documents in its own publication mapping. Other documents in the same collection, such as documents a pull route treats as remote-authoritative, are never updated, moved, or archived by it, so mixed authority in one collection is safe as long as no note is both pushed and pulled.

The focused `pull outline` and `publish outline` commands remain compatible lower-level surfaces. Named routes compose those same planners and durable identities; future generic connectors and daemon-triggered execution will reuse this route contract. See [Local information hub and external wikis](information-hub.md).
