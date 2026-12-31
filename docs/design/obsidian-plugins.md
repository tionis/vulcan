# Obsidian plugins: capabilities, adapters, and boundaries (roadmap OBS.1)

Status: inventory, 2026-12-26; brought up to date by OBS.10 on 2026-12-28 (§7 combined fixtures,
§8 follow-ups, §9 completion evidence). This is the OBS.1 record behind the OBS appendix of
[`docs/ROADMAP.md`](../ROADMAP.md): which native Vulcan capability owns each workflow the project's
Obsidian plugins suggest, which adapters exist or are planned, the upstream versions reviewed, what
each plugin persists, which public names still carry plugin names, and what Vulcan deliberately does
not do. OBS.10 keeps the matrix current as subphases land.

The rule it applies (OBS, "Capability and compatibility boundary"): native models, commands,
configuration, JSON reports, daemon routes, MCP tools, and skills use Vulcan capability names. A
plugin name appears only where an adapter is selected (`config import <plugin>`,
`--format waypoint`), in compatibility profiles, in provenance, and in diagnostics. Markdown and
ordinary vault files stay canonical; plugin settings are optional, read-only migration inputs.

## 1. Capability-to-adapter matrix

Columns: **format** = persisted-format compatibility (Vulcan reads or writes what the plugin leaves
in notes); **import** = a settings importer from `.obsidian/plugins/<id>/data.json`; **profile** = a
conformance profile or format selector; **provider** = a network or external-tool integration;
**headless** = a CLI/MCP workflow usable without an editor; **daemon** = daemon jobs, routes, or
watchers; **web app** = behavior that needs an editor and belongs to the web app (Phase 14).
"Done" names the shipped surface, "planned" the roadmap item, "none" a deliberate absence.

| Plugin | Native capability and owner | Format | Import | Profile | Provider | Headless | Daemon | Web app only |
|---|---|---|---|---|---|---|---|---|
| HedgeSync | HedgeDoc connector, `vulcan-app/src/hedgedoc/` (15.8) | done: the `hedgedoc` frontmatter binding in every form HedgeSync accepts | none: credentials and per-device link state stay in the plugin | `connector = "hedgedoc"` routes | done: the `hedgesync-core` crate, in process | done: `vulcan hedgedoc create\|open\|share`, routes | done: live sessions, REST, schedules | none (the web app co-edits Vulcan notes, not HedgeDoc pads) |
| Seafile Sync Improved | device and file-tree sync (Phase 12, on hold for geth) | none: policy file, ignore file, and conflict copies are ordinary files | none, ever: credentials and device state | none | none in OBS; a supervised Seafile client is Phase 12 work | none | none | none |
| Broken Links | link diagnostics, `vulcan-core/src/link_diagnostics.rs` and `doctor` (OBS.2) | none: the plugin persists nothing | none: its settings are tree-view state | none | none | done: `doctor` codes, `--group-by folder\|file\|target`, `--path`, `--code`, `--target` | done: the REST doctor takes the same filters | the tree view's expand/sort state |
| Waypoint (and Landmark) | generated navigation, `vulcan-core/src/navigation/`, `vulcan-app/src/navigation.rs` (OBS.3) | done: triggers and `%% Begin/End Waypoint\|Landmark %%` regions | done: `vulcan config import waypoint` | done: `--format waypoint` | none | done: `vulcan navigation plan\|reconcile`, move integration, export policy | done: watch-event reconciliation | none |
| Wikilink Types | typed relationships, `vulcan-core/src/relationships/`, `vulcan-app/src/relationships.rs` (OBS.4) | done: `@type` alias annotations and registry-named frontmatter properties as derived edges (`vulcan graph relationships`, `file.relationships`) | done: `vulcan config import wikilink-types` (`relationshipTypes`) | done: `--format wikilink-types` on reconcile | none | done: `vulcan refactor relationships reconcile`, doctor's `relationships` section | none yet: the REST doctor reports drift, no watch job | `@type` autocomplete |
| VCF Contacts | contact records and vCard interchange (OBS.5); address books as reference sources (15.11) | done: its `KEY[index:TYPE].SUBKEY` keys read and written over the native contact record (`[contacts] format = "vcf-contacts"`) | done: `vulcan config import vcf-contacts` (folder, hashtag, default fields, UID processor); never `CardDAV.authKey` | done: fixture round trip in `contacts_cli.rs` | 15.11 reads CardDAV address books; no sync in OBS | done: `vulcan contact import-vcf\|export-vcf\|validate\|query` (`contacts` alias); `search`/`show` read contact sources | 15.11 refresh | contact forms and actions |
| QuickAdd | templates, capture, and automation (9.13, done; boundary confirmed in §5) | done: capture and template format tokens | done: `vulcan config import quickadd` | none | none (its AI settings map to `quickadd.ai` with keys from the environment) | done: `note append` tokens, `template` commands, the chat bot's `/qa` | the chat bot | editor selection, command palette, Macro/Multi UI |
| Local Images Plus | asset localization, `vulcan-core/src/assets/`, `vulcan-app/src/assets/` (OBS.6) | done: its output is ordinary attachments and embeds (fixture), and localized references use the same forms | done: `vulcan config import local-images-plus` | none | done: guarded HTTP downloads | done: `vulcan assets localize\|duplicates\|dedupe\|orphans\|convert` | none (scans never download) | paste/drop interception |
| LanguageTool | language diagnostics, `vulcan-core/src/language_check.rs`, `vulcan-app/src/language_check.rs` (OBS.8) | done: `lt-language` (and `lt_language`), `lt-picky`, `lt-dictionary`, `lt-disabledRules`, `lt-disabledCategories` are per-note check options through the `languagetool` property adapter | done: `vulcan config import languagetool` (server, account name, language, variants, mother tongue, picky mode, rules, categories, dictionary; never the API key) | none | done: the LanguageTool `/v2/check` API behind the `LanguageChecker` boundary, annotated text with UTF-16 offsets | done: `vulcan lint language`, `vulcan lint apply` | none (scans, doctor, and the daemon never check) | inline underlines, hover, accept/reject, checking as you type |
| Auto Link Title | link-title enrichment, `vulcan-core/src/link_titles.rs`, `vulcan-app/src/link_titles.rs` (OBS.9) | done: `[Title](url)` with its escaping and `...` truncation; leftover `Fetching Title#` placeholders are missing titles | done: `vulcan config import auto-link-title` (`websiteBlacklist`, `maximumTitleLength`; never the API key) | none | done: `fetch_page_title`, the guarded fetch with checked redirects | done: `vulcan refactor link-titles` | none (scans and doctor never fetch) | paste/drop interception |
| @ Symbol Linking | ordinary link semantics (no adapter; boundary confirmed in §6) | done: its output needs no parser mode | none: its settings drive the suggestion popup only | none | none | none needed | none | the trigger-symbol suggestion popup |
| Wayback Archiver (listed, not in OBS.1's list) | web archival, `vulcan-core/src/web_archive/`, `vulcan-app/src/web_archive/` (OBS.7) | done: annotation links after the original (`[(Archived on …)](snapshot)`, `<a>` after HTML), replaced destinations, `archive_<key>` properties | done: `vulcan config import wayback-archiver` (profiles, the active profile; never the SPN keys) | none | done: `wayback` (CDX lookup, Save Page Now 2 capture) and `archive_today` (`TimeMap` lookup only); Web Gyotaku recognized, no adapter | done: `vulcan web archive` | none (scans and doctor never contact an archive) | editor commands, context menus, progress modal, failed-archive log |

## 2. Reviewed upstream versions

Each plugin was reviewed at one commit on 2026-12-26 (Waypoint earlier, for OBS.3). These pins are
evidence for the statements in this document, not conformance claims; adopting a later version is
a deliberate review.

| Plugin (`id`) | Version | Repository and commit | Commit date | License |
|---|---|---|---|---|
| HedgeSync (`hedgesync`) | 0.7.1 | `tionis/obsidian-hedgesync` `6731530e` | 2026-12-05 | MIT |
| Seafile Sync Improved (`seafile-improved`) | 0.5.2 | `tionis/obsidian-seafile-improved` `d6806cc7` | 2026-08-22 | GPL-3.0 |
| Broken Links (`broken-links`) | 1.2.2 | `ipshing/obsidian-broken-links` `a59e98ef` | 2024-10-24 | GPL-3.0 |
| Waypoint (`waypoint`) | 3.0.1 | `IdreesInc/Waypoint` `da6d174f` | 2025-12-28 | MPL-2.0 |
| Wikilink Types (`wikilink-types`) | 1.0.1 | `penfieldlabs/obsidian-wikilink-types` `b66f8e67` | 2026-05-19 | AGPL-3.0 |
| VCF Contacts (`vcf-contacts`) | 2.4.2 | `broekema41/obsidian-vcf-contacts` `2046d284` | 2026-11-26 | MIT |
| QuickAdd (`quickadd`) | 2.37.1 | `chhoumann/quickadd` `c6d82713` | 2026-12-25 | MIT |
| Local Images Plus (`obsidian-local-images-plus`) | 0.20.8 | `Sergei-Korneev/obsidian-local-images-plus` `8468e740` | 2026-12-22 | MIT |
| LanguageTool (`languagetool`) | 1.6.0 | `wrenger/obsidian-languagetool` `cdcc8e7b` | 2026-12-24 | AGPL-3.0 |
| Auto Link Title (`obsidian-auto-link-title`) | 1.5.5 | `zolrath/obsidian-auto-link-title` `6b9da366` | 2024-12-15 | MIT |
| @ Symbol Linking (`at-symbol-linking`) | 2.1.0 | `Ebonsignori/obsidian-at-symbol-linking` `caef934c` | 2026-07-10 | MIT |
| Wayback Archiver (`wayback-archiver`) | 3.1.1 | `ishizueitaro/obsidian-wayback-archiver` `8f0e35f8` | 2026-11-13 | MIT |

@ Symbol Linking is no longer in Obsidian's community plugin list (checked 2026-12-26); its
repository is current. **Vendoring:** no upstream file is vendored. Every fixture in §7 is written
by hand from the reviewed source, so the GPL and AGPL licenses above never reach Vulcan's tree. A
later conformance suite that wants upstream test files must check the license first and vendor
only MIT or MPL files, minimal and with provenance.

## 3. What each plugin persists

File references are to the reviewed commits. "Secrets" lists settings that must never reach
Vulcan's shared configuration, notes, cache, or logs.

### HedgeSync

- **Settings** (`src/settings.ts`): `defaultServerUrl`, `sessions` (per server: `cookie` or
  `secretId`, `user`, `source`, `savedAt`, `checkedAt`, `status`, `error`),
  `frontmatterLinkProperty` (default `hedgedoc`), `autoPushOnSave`, `autoPushDebounceMs`,
  `requestTimeoutMs`, `warnBeforeOverwrite`, `liveSyncAutoStart`, `translateLinks`, `linkPairs`
  (note path to hedgesync-core's agreed-pair state). Legacy: 0.1.x `sessionCookie`.
- **Secrets:** the `connect.sid` cookie (SecretStorage, or `cookie` in `data.json` as a fallback).
- **In notes:** one frontmatter property holding a full URL (also `/s/`, `/p/`, and
  `/<id>/publish|slide|download|...` forms), a bare note ID resolved against the default server, or
  an object (`url`/`href`/`link`, or `noteId`/`id` with `serverUrl`/`server`). Only the body syncs.
- **Mutation:** pull replaces the body and keeps frontmatter byte for byte; push on command or on
  save; live sync per open file.
- **Without the plugin:** an ordinary note with a URL property. Vulcan reads the binding
  (`vulcan-app/src/hedgedoc/`), and `linkPairs` stays device state that Vulcan does not import.

### Seafile Sync Improved

- **Settings** (`src/settings.ts`): host, account, library, device, sync interval, conflict
  resolution, local history, deletion protection, the per-category Obsidian sync policy, and
  library encryption metadata.
- **Secrets:** `authToken`, `repoToken`, and library passwords (SecretStorage; blanked in
  `data.json`).
- **In the vault:** `.obsidian-seafile-sync.json` (the shared sync policy), `seafile-ignore.txt`
  with a managed block between `# BEGIN Obsidian Seafile Sync managed defaults` and `# END ...`,
  and conflict copies named `<path> (SFConflict <account> <YYYY-MM-DD-HH-MM-SS>)[-N]`, the suffix
  after the extension. Sync state lives in the plugin folder and Obsidian's local storage.
- **Mutation:** background two-way file sync, three-way merges of text and settings, conflict copies.
- **Without the plugin:** a normal folder. Vulcan indexes the policy and ignore files as files and
  never as notes, and a conflict copy is not a Markdown note because of its suffix. `doctor` lists
  SFConflict copies (either suffix placement, the desktop client's before the extension too) in
  `sync_conflict_copies` beside Syncthing's (2026-12-26).

### Broken Links

- **Settings** (`src/main.ts`): `groupBy`, the three expanded-item lists, `folderSort`, `fileSort`,
  `linkSort`, `linkFilter`, `ignoredFolders`, `consolidateLinks`, `version`. Legacy: before 1.2.0
  the enums were strings (`"folder"`, `"nameAsc"`), migrated to numbers on load.
- **In notes:** nothing. The view checks links, embeds, frontmatter links, headings, and block ids.
- **Without the plugin:** no trace. `doctor` (OBS.2) covers the checks and the grouping.

### Waypoint

- **Settings** (`main.ts`): `waypointFlag`, `landmarkFlag`, `stopScanAtFolderNotes`,
  `showFolderNotes`, `showNonMarkdownFiles`, `foldersOnTop`, `debugLogging`, `useWikiLinks`,
  `useFrontMatterTitle`, `showEnclosingNote`, `folderNoteType`, `folderNoteFilename`,
  `ignorePaths`, `useSpaces`, `numSpaces`. No secrets.
- **In notes:** `%% Waypoint %%`/`%% Landmark %%` triggers expand to `%% Begin Waypoint %%` ...
  `%% End Waypoint %%` regions (callout form when the trigger line starts with `>`).
- **Mutation:** automatic on file create, delete, or rename; only the region is replaced.
- **Vulcan:** OBS.3 implements all of it; [`docs/guide/navigation.md`](../guide/navigation.md)
  lists the deliberate differences.

### Wikilink Types

- **Settings** (`src/types.ts`, `src/config.ts`): `relationshipTypes: [{key, label,
  description}]`, 24 defaults; duplicate keys are dropped and a malformed entry resets the whole
  registry to the defaults.
- **In notes:** `@type` words in a wikilink alias, matched by `(?:^|\s)@([\w-]+)` inside
  `\[\[([^\]|]+)\|([^\]]+)\]\]` (so `ops@example.com` is not a type, and several types may share
  one link); unknown types stay text; code is skipped. The plugin keeps one frontmatter key per
  registry type holding a deduplicated list of `"[[Target]]"`.
- **Mutation:** on every save it rewrites those frontmatter keys and **deletes a registry key that
  has no annotated link**, including a hand-written `references:`. OBS.4 must report that drift
  rather than imitate the deletion.
- **Without the plugin:** the alias shows `@supersedes` as display text, and the lists stay ordinary
  link properties (fixture `wikilink-types`).
- **Vulcan:** OBS.4 implements the registry, its importer, the annotation grammar, derived edges,
  doctor findings, and add-only reconciliation; [`docs/guide/relationships.md`](../guide/relationships.md)
  lists the deliberate differences (no deletion of unannotated keys, comments never annotate).

### VCF Contacts

- **Settings** (`src/settings/`): `contactsFolder`, `defaultHashtag`, `processors`
  (`UidProcessor`, `SyncUnknownProcessor`), `syncSelected`, `syncEnabled`, `groupInsights`,
  `CardDAV` (`addressBookUrl`, `syncInterval`, `authKey`, `authType`).
- **Secrets:** `CardDAV.authKey`, in plain text (an API key or base64 `user:pass`).
- **In notes:** frontmatter keys `KEY[index:TYPE].SUBKEY`: `N.PREFIX|GN|MN|FN|SUFFIX` (`N.FN` is
  the family name), `EMAIL[HOME]`, `TEL[CELL]`, `ADR[HOME].STREET|LOCALITY|REGION|POSTAL|COUNTRY`,
  duplicates as `TEL[1:CELL]`, plus `FN`, `ORG`, `BDAY` (YYYY-MM-DD), `UID`
  (`urn:uuid:...`), `KIND`, `CATEGORIES`, `X-*`; `PHOTO` is an inline `data:` URI; the body has a
  `#### Notes` section and hashtags for the categories. File names come from the name parts.
- **Mutation:** re-serializes the whole frontmatter on edits; a background job adds `UID`s every
  five minutes; CardDAV pull overwrites differing local fields.
- **Without the plugin:** notes with many flat properties; Vulcan keeps every key verbatim
  (fixture `vcf-contacts`).
- **Adapter (OBS.5, 2026-12-27):** `vulcan-core/src/contacts/` reads and writes these keys over the
  native contact record, following the plugin's duplicate-index rule and keeping values
  vCard-escaped as it does; `vulcan config import vcf-contacts` maps `contactsFolder`,
  `defaultHashtag`, `createFieldsKeys`, and `processors.UidProcessor`. `docs/guide/contacts.md` pins
  the mapping and what the keys cannot carry.

### QuickAdd

- **Settings** (`src/settings.ts`): `choices`, `templateFolderPaths` (legacy
  `templateFolderPath`), `globalVariables`, `ai` (`providers` with `apiKey` or, since the secret
  storage migration, `apiKeyRef`), UI and input options, and a `migrations` record.
- **Choice kinds:** `Capture`, `Template`, `Macro`, `Multi`.
- **Format tokens** (`src/constants.ts`): `{{DATE}}`, `{{TIME}}`, `{{VDATE}}`, `{{VALUE}}`,
  `{{NAME}}`, `{{MVALUE}}`, `{{GLOBAL_VAR}}`, `{{FIELD}}`, `{{PROPERTY}}`, `{{TITLE}}`,
  `{{LINKCURRENT}}`, `{{FILENAMECURRENT}}`, `{{FOLDERCURRENT}}`, `{{SELECTED}}`, `{{CLIPBOARD}}`,
  `{{MACRO}}`, `{{TEMPLATE}}`, `{{RANDOM}}`, and the periodic-note tokens.
- **Secrets:** stored provider API keys.
- §5 is the boundary.

### Local Images Plus

- **Settings** (`src/config.ts`): processing triggers (`processCreated`, `processAll`,
  `realTimeUpdate`, `realTimeUpdateInterval`), scope patterns, `saveAttE`, `mediaRootDir`
  (`_resources/${notename}`), `FileNameTemplate` (`${md5}_MD5`), conversion, cleanup
  (`removeMediaFolder`, `removeOrphansCompl`), link output (`useMarkdownLinkFormat`,
  `saveSourceUrl`). Legacy: `useMD5ForNewAtt` becomes `FileNameTemplate`.
- **In notes:** downloaded media under the media folder, embeds with captions, optional
  `[Source](url)` lines, frontmatter embeds.
- **Mutation:** automatic and aggressive: downloads on create and modify, moves and renames pasted
  attachments, trashes attachment folders when notes are deleted, removes orphans on command.
- **Without the plugin:** ordinary attachments (fixture `local-images-plus`).

### LanguageTool

- **Settings** (`src/settings.ts`): endpoint and server, `username`, auto-check, picky mode,
  languages and varieties, `dictionary`, `syncDictionary`, rule and category lists, synonyms,
  `injectProperties`. Legacy: `apikey` (moved to secret storage), comma-separated rule strings,
  `remoteDictionary`.
- **Secrets:** the API key.
- **In notes:** read only: `lt-language` (legacy `lt_language`), `lt-picky`, `lt-autoCheck`,
  `lt-dictionary`, `lt-disabledRules`, `lt-disabledCategories`. The personal dictionary lives in
  `data.json`.
- **Mutation:** only when a suggestion is accepted in the editor.
- **Without the plugin:** ordinary properties (fixture `languagetool`).
- **Vulcan (OBS.8, 2026-12-27):** `vulcan lint language` sends notes as the plugin does, as
  LanguageTool annotated text (`data`) whose markup carries `interpretAs` context: `DUMMY` for
  inline code, math, and links without text, paragraph breaks between blocks; Vulcan builds it
  from pulldown-cmark spans instead of mdast and also leaves URLs, tags, block ids, inline field
  keys, callout markers, template expressions, and generated navigation regions out of the prose.
  Offsets are read as the plugin reads them, in UTF-16 units over the request's text with markup.
  Matches are classed and filtered by the dictionary as `lintClass` and the editor do. The
  per-note properties are read as `getEditorSettings` reads them (the language and picky mode
  replace, the lists extend). `vulcan config import languagetool` maps `serverUrl`, `username`,
  `staticLanguage` (empty as `auto`), `motherTongue`, the `languageVariety` values as preferred
  variants, `pickyMode`, the rule and category lists (arrays or the legacy comma strings), and
  `dictionary`; the API key (`apikey`, `apikeySecret`), dictionary sync, auto-check, synonyms,
  and `preferredLanguages` are reported as skipped. Suggestions are applied only by
  `vulcan lint apply` from a saved report.

### Auto Link Title

- **Settings** (`settings.ts`): paste and drop toggles, `websiteBlacklist`, `maximumTitleLength`,
  `useNewScraper`, `linkPreviewApiKey`, `useBetterPasteId`; the stored regexes are inert.
- **Secrets:** `linkPreviewApiKey`.
- **In notes:** standard `[Title](url)` with `|` escaped; while fetching, a placeholder
  `[Fetching Title#abcd](url)` that stays if Obsidian closes mid-fetch.
- **Without the plugin:** ordinary links (fixture `mixed`). `doctor` lists leftover placeholders in
  `link_title_placeholders` (code `link-title-placeholder`, 2026-12-26).
- **Vulcan (OBS.9, 2026-12-27):** `vulcan refactor link-titles` writes the plugin's format: the
  title escaped as `escapeMarkdown` escapes it (plus `$` and a tag-starting `#`, which Vulcan would
  otherwise read as math or a tag) and cut as `shortTitle` cuts it, except that the cut comes
  before escaping so it never splits an escape. Like the plugin's new scraper it takes the
  `<title>` (then Open Graph and Twitter titles, which the plugin ignores) and names a non-HTML
  response by its file name; unlike it, a page without a title or a failed request leaves the link
  as written instead of writing the URL or "Title Unavailable". Placeholders count as missing
  titles. `vulcan config import auto-link-title` maps `websiteBlacklist` (a host entry covers
  subdomains rather than any substring of the URL; path entries without a scheme are reported)
  and `maximumTitleLength`.

### Wayback Archiver

- **Settings** (`src/core/settings.ts`): `activeProfileId` and `profiles` (per profile:
  `archiveLinkMode` `append`/`replace`, `archiveLinkText` with `{date}` and `{provider}`,
  `dateFormat` (date-fns), `ignorePatterns` (defaults to the archive hosts), `ignoredDomains`,
  `archiveBareUrls`, `archiveProperties`, `substitutionRules`, `apiDelay`, `maxRetries`,
  `archiveFreshnessDays`, `fallbackToLatestSnapshot`, throttle settings, `pathPatterns`,
  `urlPatterns`, `wordPatterns`, the SPN2 capture options, archive.today experimental-submit
  settings, `defaultArchiveProviders` and `archivePolicies` per URL pattern), plus
  `failedArchives` and `pendingArchives` queues.
- **Secrets:** the Save Page Now access and secret keys (SecretStorage, or `spnAccessKey` and
  `spnSecretKey` in `data.json` as a legacy fallback).
- **In notes** (`src/utils/LinkUtils.ts`, `contentManipulator.ts`, `propertyLinks.ts`): append
  mode inserts ` [(Archived on <date>)](<snapshot>)` after a Markdown link or bare URL and
  ` <a href="<snapshot>">…</a>` after an HTML link; an annotation counts as present when an
  archive link follows within 300 characters, separated only by whitespace. Replace mode swaps the
  destination for the snapshot and drops an adjacent annotation of the same page. Property URLs
  get `archive_<key>` (a list for list values). Snapshot URLs: `web.archive.org/web/<14 digits>/`,
  `archive.<today|is|md|ph|vn|li|fo>/<14 digits>/` (normalized to `archive.md`), and
  `megalodon.jp/YYYY-MMDD-hhmm-ss/`.
- **Mutation:** editor and file commands, context menus, and a batch over the vault, with a
  pending queue for archive.today submissions and a failed-archive log in `data.json`.
- **Without the plugin:** ordinary links and properties.
- **Vulcan (OBS.7, 2026-12-27):** `vulcan web archive` reads and writes the same forms, with
  three differences: an annotation must follow on the same line (separated by spaces or tabs),
  so a link on the next line is never taken for one; the `{date}` is the snapshot's date rather
  than the day of the run; and an annotation for another URL, several matching annotations, or
  a conflicting property value is reported instead of being appended to or replaced. Captures
  use Save Page Now 2 as the plugin does (`skip_first_archive`, `if_not_archived_within` from the
  freshness window); lookups use the CDX server and archive.today's Memento `TimeMap` rather than
  its `/latest/` redirect. archive.today submission (a CAPTCHA-guarded browser flow) and Web
  Gyotaku captures are not attempted. No queue or log is kept: the notes are the state, and a
  rerun continues from them. `vulcan config import wayback-archiver` (2026-12-28) turns each
  profile into `web.archive.profiles.<id>` and `activeProfileId` into `default_profile`, writing
  only the settings a profile holds; `dateFormat` is converted to `strftime`. `pathPatterns` (an
  allowlist of note paths) has no Vulcan equivalent, nor do `wordPatterns`, `archivePolicies`, or
  the Megalodon provider: they are reported, as are patterns Rust's regular expressions reject
  (the plugin falls back to a substring match only for patterns JavaScript rejects).

### @ Symbol Linking

- **Settings** (`src/settings/settings.ts`): `globalTriggerSymbol`, `includeSymbol`,
  `limitLinkDirectories` (folder and symbol), `showAddNewNote`, `addNewNoteFolders` (folder,
  symbol, template), `includeSymbolInNewFileName`, legacy `addNewNoteTemplateFile` and
  `addNewNoteDirectory`, `useCompatibilityMode`, `leavePopupOpenForXSpaces`,
  `allowedCodeBlockTypes`, `invalidCharacterRegex`, `invalidCharacterRegexFlags`,
  `insertFileNameOnly`, `removeAccents`. No secrets.
- **In notes:** whatever Obsidian's `generateMarkdownLink` writes for the chosen file, with the
  alias `<symbol><alias or file name>` (§6).

## 4. Public names that carry plugin names

Audited 2026-12-26 across CLI groups, config sections, JSON values, daemon routes, MCP tools, and
bundled skills. Selectors that pick an adapter or syntax are legitimate and stay: `config import
<plugin>`, `navigation --format waypoint`, `template --engine templater`, `query --engine dql`,
`[navigation] waypoint_marker`/`landmark_marker`, `[integrations.hedgedoc]`, `vulcan hedgedoc`
(an external service), `vulcan calendar full-calendar` (a migration adapter), and the `excalidraw`
document kind (a file format). Surfaces already native: `vulcan tasks`, `vulcan navigation`,
`vulcan periodic`/`daily`, `vulcan git`, `vulcan canvas`, `vulcan template`, `vulcan contact`, and
every MCP tool name.

Native capabilities that still carry a plugin name, with the proposed native name:

| Surface | Today | Proposed | Compatible step |
|---|---|---|---|
| CLI group | `vulcan kanban` | `vulcan board` | **done**: `board` is a visible alias (§4.1) |
| MCP argument | `task_create.kind = "tasknote"` | `"file"`, matching `task_query.source` and `tasks list --source` | **done**: `file` is accepted (§4.1) |
| CLI group | `vulcan dataview inline\|query\|query-js\|eval` | `query --engine dql` (exists), `vulcan fields` for inline fields, `vulcan run`/`note get --evaluate` for JS blocks | question |
| CLI group | `vulcan numerals`, `vulcan metabind` | a calculation command and a bound-field command | question |
| CLI flag | `--dataviewjs off\|static\|on` | `--js-blocks` (it gates all JS block evaluation) | question |
| Config | `[tasknotes]` | `[tasks.files]` (beside `[tasks]`) | question |
| Config | `[kanban]` | `[boards]` | question |
| Config | `[dataview]`, which also holds the general JS limits | `[queries]`, with the JS limits under `[js_runtime]` | question |
| Config | `[quickadd]` | `[capture]` | question |
| Config | `[templates] templater_folder`, `obsidian_folder` | `folders = [...]` with a source per folder | question |
| JSON value | reminder `source: "tasknote"`, hub make-task `kind: "tasknote"`, Bases source `"tasknotes"` (accepts `"file"`) | `"file"` | question (output values are a breaking change) |
| REST routes | `/{id}/dataview/{inline\|query\|query-js\|eval}`, `/{id}/metabind/*` | `/{id}/query?engine=dql`, `/{id}/fields`, `/{id}/bound-fields/*` | question |
| Skill | `dataview-and-bases` | `dynamic-queries-and-views` | question (installed copies refresh by name) |
| Chat bot | `/qa` with alias `/quickadd` | `/capture`, keeping both aliases | question |

**Support policy for aliases:** an alias keeps the old name working for at least one minor release
after the native name ships and is announced in the changelog; removal is a breaking change noted
there. Renaming config sections and output values is breaking for existing vaults, scripts, and
REST clients, so none is done here; each "question" row waits for Eric's decision.

### 4.1 Aliases added in OBS.1

- `vulcan board` runs `vulcan kanban` (a visible clap alias, so help lists it).
- MCP `task_create` accepts `kind: "file"` for a TaskNotes-format task file, as `task_query`
  already accepts `source: "file"`; `tasknote` keeps working.

## 5. The QuickAdd boundary

Confirmed 2026-12-26 against QuickAdd 2.37.1 and pinned by
`vulcan-app/tests/obsidian_plugin_boundaries.rs` over the `quickadd` fixture. Vulcan does not build
a macro engine.

**Supported.**

- `vulcan config import quickadd` imports `Capture` and `Template` choices, the template folder
  (from `templateFolderPaths` or the legacy `templateFolderPath`; only the first of several),
  `globalVariables`, and `ai` (stored API keys are reported and must come from the environment).
- Template discovery includes the imported folder (`quickadd.template_folder`) after
  `.vulcan/templates`, the Templater folder, and the core Templates folder.
- Format tokens render in `note append`, templates, and choices: `{{DATE[:format][+offset]}}`,
  `{{TIME[:format]}}`, `{{VDATE:name,format[|default]}}`, `{{VALUE[:name][|default]}}`,
  `{{NAME}}`, `{{GLOBAL_VAR:name}}`, `{{TITLE}}`, `{{FILE_NAME}}`/`{{FILENAMECURRENT}}`,
  `{{FILE_PATH}}`, `{{LINKCURRENT}}`, and the template variables of 9.7.1. Agents pass values with
  `--var`; an unanswered `{{VALUE}}` fails with `template_input_required`.
- Capture choices run headlessly (append, prepend, or after a heading, optionally as a task,
  creating the note if the choice says so); template choices create the note in the choice's
  first folder. The chat bot's `/qa <choice> <value>` runs them.

**Mapped elsewhere.** `Macro` and `Multi` choices are reported by the importer with their
migration: a `vulcan run --script` script or shell automation, which can call `note append`,
`template create`, and the other commands a macro's steps stood for. `Wait` steps are shell
`sleep`; user scripts become `vulcan run` scripts. Choice types the importer does not know are
reported as unsupported.

**UI-only.** Choices that capture to the active file, ask for a folder or file, or open the
created note are refused with the reason when run headlessly. `{{SELECTED}}`, `{{CLIPBOARD}}`,
`{{MACRO:...}}`, and other tokens Vulcan does not implement stay in the text as written, never
silently dropped. Editor commands, the command palette, the one-page input form, URI callbacks,
and the AI assistant UI stay in Obsidian.

**Answers shared.** A template choice asks for `{{VALUE}}` once: the answer that names the file
(`fileNameFormat`, `{{VALUE}}` by default) also answers `{{VALUE}}` in the template body, as
QuickAdd reuses it (2026-12-26; it failed with `template_input_required` before).

## 6. The @ Symbol Linking boundary

Confirmed 2026-12-26 against @ Symbol Linking 2.1.0 and pinned by
`vulcan-app/tests/obsidian_plugin_boundaries.rs` over the `at-symbol-linking` fixture. No parser
mode is needed:

- The plugin inserts whatever Obsidian's `generateMarkdownLink` writes for the chosen file with the
  alias `<symbol><alias or file name>`: `[[Evan Bonsignori|@Evan]]`, or with Markdown links
  `[@Evan](<Evan Bonsignori.md>)` or `[@Ünal Çelik](../People/%C3%9Cnal%20%C3%87elik.md)`,
  following the vault's "Use [[Wikilinks]]" and "New link format" settings. Vulcan resolves these
  as any other link; the display text keeps the symbol through moves and renames.
- Aliases come from the target's `alias`/`aliases`; they only change the display text, which
  Vulcan stores as written.
- Folder limits and per-symbol folders (`$` for `References/`) only filter suggestions.
- Notes created from the popup use a template with the core Templates variables `{{title}}`,
  `{{date}}`, and `{{time}}`, which Vulcan's templates support (9.7.1).
- A typed `@name` that was not picked from the popup is plain text.

**Hazard:** a non-`@` trigger can collide with Markdown syntax. With `$`, two links on one line,
`[$A](a.md) and [$B](b.md)`, read as inline math between the two dollars in Vulcan (and by
Obsidian's math rules); a single `$` link per line is unaffected. Prefer `@` or another symbol
with no Markdown meaning.

**Deferred to the web app (Phase 14):** symbol-triggered suggestions, creating notes from the
popup, and paste or editor interception.

## 7. Fixtures

Each vault in `tests/fixtures/vaults/obsidian-plugins/` is written by hand from the reviewed source,
names its upstream version in its README, and stands alone: the tests copy one into a temporary
directory, so no test reads a user's `.obsidian/plugins/` tree.

| Vault | Covers | Tests |
|---|---|---|
| `quickadd` | every choice kind, legacy `templateFolderPath`, a nested Unicode folder, a stored API key | `obsidian_plugin_boundaries.rs` |
| `at-symbol-linking` | wikilinks and Markdown links with symbols, aliases, nested folders, percent-encoded Unicode, angle brackets, a second trigger, a template-created note | `obsidian_plugin_boundaries.rs` |
| `waypoint` | settings, a waypoint, a landmark, a pruned child waypoint, `ignorePaths`, case-insensitive ordering, Unicode | `obsidian_plugin_formats.rs` |
| `wikilink-types` | multiple types per link, natural `@` text, e-mail addresses, code, frontmatter lists, accents | `obsidian_plugin_formats.rs` |
| `vcf-contacts` | bracketed and dotted keys, an indexed duplicate, an inline avatar, an organization in a nested folder, a CardDAV key | `obsidian_plugin_formats.rs` |
| `hedgesync` | every binding form, a cookie, the 0.1.x `sessionCookie` | `obsidian_plugin_formats.rs` |
| `local-images-plus` | a localized image in a note-named folder, wiki and Markdown embeds, a frontmatter embed, a remote image | `obsidian_plugin_formats.rs` |
| `languagetool` | `lt-*` properties, the legacy `lt_language`, legacy settings with a plain API key | `obsidian_plugin_formats.rs` |
| `seafile-improved` | the policy file, the ignore file's managed block, a conflict copy | `obsidian_plugin_formats.rs` |
| `wayback-archiver` | append annotations after Markdown, bare, and HTML links, a replaced destination, archive.today on `archive.md`, `archive_<key>` lists, an edited link, a pending link, Unicode, plaintext Save Page Now keys | `obsidian_plugin_formats.rs` |
| `mixed` | malformed settings (truncated JSON, wrong types, a duplicate registry key), legacy settings, case-variant links, Auto Link Title output, a pending waypoint trigger | `obsidian_plugin_formats.rs` |

OBS.10 adds four vaults in `combined/` that put two capabilities in one vault, tested by
`vulcan-cli/tests/obs_combined_fixtures.rs`. Each is indexed again with a full scan, an incremental
scan, and a rebuild, and the whole cache (document IDs read as paths, timestamps and scan clocks
left out) and the derived reports must not change:

| Vault | Covers |
|---|---|
| `combined/folder-notes-waypoints` | Waypoint's `CUSTOM_FILENAME` folder notes (`README`), a waypoint passing through a landmark and stopping at a child waypoint, a move with `on_change = "reconcile"` and back byte for byte, a conversion to `{{folder_name}}` notes |
| `combined/relationships-queries` | a Wikilink Types registry over an mdbase collection whose type declares `supersedes[]` as a link field, a Dataview table and a Bases formula reading `file.relationships`, reconciliation into frontmatter through the mdbase write route |
| `combined/contacts-avatars` | native contacts with an attachment avatar, a `data:` avatar, and none, under a waypoint; export, re-import, and an avatar move |
| `combined/assets-archives` | a `data:` image and a remote image followed by its Wayback Archiver annotation; localization leaves every annotation as written and `web archive` plans the same afterwards |

The fixtures found two bugs, fixed with them: full scans left canvas, Excalidraw, and
percent-comment rows for replaced documents (the last grew with every full scan), and contact
validation and export read an avatar link a move had shortened as a literal path. They also show
that moving a note rewrites its still-valid vault-path links (`[[Garden/Beds/README]]`) to the
shortest unambiguous form, so such a move and its reverse do not restore the note byte for byte;
that is general move behavior, left as a follow-up.

The tests assert that each vault scans and passes `doctor` without the plugins, that plugin
markup stays ordinary Markdown, that malformed settings fail only an explicit import (QuickAdd's
also show in `doctor`'s config section, since they seed the configuration), and that no credential
from plugin settings reaches the cache.

## 8. Explicit non-work and follow-ups

**Not built, by decision:**

- A QuickAdd macro engine, `{{MACRO}}`, `{{SELECTED}}`, and editor commands (§5).
- A parser mode for @ Symbol Linking (§6).
- Seafile synchronization, its policy file, and its ignore file (Phase 12; geth owns replication).
- Importing any credential from plugin settings: HedgeSync cookies, Seafile tokens, the VCF
  Contacts CardDAV key, LanguageTool and Auto Link Title API keys, QuickAdd provider keys, Wayback
  Archiver's Save Page Now keys.
- Broken Links' tree state, Auto Link Title's paste behavior, LanguageTool's underlines, and the
  plugins' suggestion popups (web app, Phase 14).
- Imitating plugin side effects that lose data: Wikilink Types deleting unannotated frontmatter
  keys, VCF Contacts re-serializing all frontmatter, Local Images Plus trashing folders.

**Follow-ups found during the inventory** (not done here):

1. ~~Share a QuickAdd template choice's `{{VALUE}}` answer with the template body (§5).~~ Done
   2026-12-26.
2. ~~List Seafile `(SFConflict ...)` copies in `doctor`'s `sync_conflict_copies`, beside
   Syncthing's.~~ Done 2026-12-26.
3. ~~Report leftover Auto Link Title placeholders (`[Fetching Title#....](url)`) in `doctor`.~~
   Done 2026-12-26.
4. The renames marked "question" in §4.

**Follow-ups found by OBS.10** (not part of it; recorded in the roadmap):

5. MCP tools and REST routes for typed relationships (`graph relationships`, reconciliation) and
   language checks (`lint language`, `lint apply`); agents reach them through the CLI today.
6. ~~`vulcan config import wayback-archiver`: the guide maps its settings by hand.~~ Done
   2026-12-28.
7. ~~A move rewrites the moved note's still-valid vault-path wikilinks (`[[Garden/Beds/README]]`)
   to the shortest unambiguous form, so a move and its reverse are not byte-identical for them.~~
   Done 2026-12-28: a move rewrites only links whose resolution it changes.
8. ~~A contact's `organization` written as a wikilink (`"[[Acme]]"`) is exported to `ORG` as
   written, brackets included; export should send the link's text.~~ Done 2026-12-28: export
   sends the alias or the target note's name, and an import bringing that text back onto the
   same note keeps the link.

## 9. Completion evidence

The OBS track is not complete merely because ordinary Markdown degrades gracefully (OBS.10). Each
plugin surface Vulcan advertises has, or lists as a gap, pinned upstream evidence (§2), focused
fixtures (§7), mutation-safety tests, and an explicit statement of what it does not do in the
editor, on the network, or for synchronization. Test files are under `vulcan-cli/tests/` unless
named otherwise; "combined" names the OBS.10 vaults.

| Surface | Fixtures | Mutation safety | Not supported (UI / network / sync) | Gaps |
|---|---|---|---|---|
| HedgeSync bindings and HedgeDoc routes | `hedgesync` | `hedgedoc_conformance.rs`; route engine tests in `vulcan-app/src/hedgedoc/` (diverged texts are conflicts unless an authority decides) | no plugin settings import (cookies and per-device state stay in the plugin); the web app co-edits Vulcan notes, not HedgeDoc pads | none |
| Seafile Sync Improved files | `seafile-improved` | read-only: conflict copies reported by `doctor`, never merged or deleted | no sync, policy, or ignore-file handling (Phase 12, on hold for geth); no credential import | none advertised beyond doctor |
| Broken Links diagnostics | `mixed` | read-only: doctor and `note --check` only suggest repairs, applied through refactors | the tree view and its expand/sort state | none |
| Waypoint / Landmark navigation | `waypoint`, combined `folder-notes-waypoints` | `navigation_cli.rs` (bytes outside regions kept, malformed regions refused, dry runs), on-change reconciliation in `obs_integration_cli.rs` and `obs_combined_fixtures.rs` | Waypoint's in-editor regeneration is the daemon's `on_change = "reconcile"`; no editor command palette | none |
| Wikilink Types relationships | `wikilink-types`, combined `relationships-queries` | `relationships_cli.rs` (reports by default, writes only with a direction, never removes), mdbase-routed reconciliation in `obs_combined_fixtures.rs` | `@type` autocomplete (web app); Vulcan never deletes unannotated frontmatter as the plugin does | MCP tool and REST route (follow-up 5); no daemon job |
| VCF Contacts notes and vCards | `vcf-contacts`, combined `contacts-avatars` | `contacts_cli.rs` (plans before writing, lossy cards refused, UID updates touch only contact keys), avatar create-only writes in `vulcan-app/src/contacts.rs` | contact forms and actions (web app); no CardDAV sync (15.11 reads address books as sources); no CardDAV key import | none |
| QuickAdd capture and templates | `quickadd` | `obsidian_plugin_boundaries.rs` in `vulcan-app/tests/` (editor-only choices refused) | Macro and Multi choices, `{{SELECTED}}`, command palette (§5) | none |
| Local Images Plus localization | `local-images-plus`, combined `assets-archives` | `assets_cli.rs` and `vulcan-app/src/assets/tests.rs` (verified create-only asset writes before one journaled note batch, permission checks before downloads, dedupe rewrites before trashing, browser-cookie sources over synthetic stores), `vulcan-app/src/browser_cookies/tests.rs`, and `vulcan-app/src/assets/convert/tests.rs` (loss diagnostics, link retargeting, originals kept or trashed) | paste and drop interception (web app); conversion only on request (`assets convert`), never while localizing | secret-store credential sources (OBS.6, waiting for a secrets surface) |
| LanguageTool diagnostics | `languagetool` | `lint_language_cli.rs`; `apply_language_suggestions` tests in `vulcan-app/src/language_check.rs` (stale notes, moved ranges, overlapping edits refused) | underlines, hover, accept/reject, checking as you type (web app); scans and the daemon never check | MCP tool and REST route (follow-up 5) |
| Auto Link Title enrichment | `mixed` | `link_titles_cli.rs` (overwrite only when asked, notes edited during fetching fail the run) | paste and selection actions (web app); the plugin's title API | MCP tool |
| @ Symbol Linking output | `at-symbol-linking` | `obsidian_plugin_boundaries.rs` move roundtrip | the trigger-symbol popup (web app) | none: no adapter is needed |
| Wayback Archiver annotations | `wayback-archiver`, combined `assets-archives` | `web_archive_cli.rs` (offline dry runs, idempotent repeats, permission denial), per-note journaled writes | editor commands, context menus, progress modal, failed-archive log; archive.today captures (CAPTCHA) | none |

Every surface is pinned in §2, scans and passes `doctor` without its plugin (§7), and keeps its
credentials out of configuration, notes, and the cache.

