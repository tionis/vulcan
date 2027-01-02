# Archival extraction scope (Roadmap 9.37)

Date: 2027-01-01. Status: accepted by Eric on 2027-01-01 ("narrow and fix"); implemented as the 7.3 extraction hardening item, and 9.37 is closed.

## Question

Phase 9.37 (archival document extraction and OCR investigation) has twelve open investigation
items. Its triage note of 2026-12-25 asks whether the investigation is still wanted next to
BlobForge, which now produces MDAF, and next to geth's ownership of large collections (decision
of 2026-11-17). This document answers that question from the roadmap, the code, BlobForge's
documentation, and Grimoire.

## Recommendation

**Narrow 9.37 to hardening the existing lightweight extraction path, and cut the rest.** The
rich-conversion half of the phase (tool evaluation, OCR and layout quality, PDF/A corpora, page
citation, conversion to canonical Markdown) is already owned by BlobForge and delivered to Vulcan
through MDAF (9.36, complete). The large-collection half (job placement, throughput at scale) is
on hold with 10.9 and 12.20 pending geth. What remains is a small, real problem in Vulcan itself:
the `[extraction]` path shipped in 7.3 has a failure mode that blocks a vault, and several of the
9.37 questions about it are cheap to answer by reading the code rather than by prototyping.

The narrowed phase would be a short implementation slice under Phase 7 hardening, not an
investigation. Per-box proposals follow.

## Evidence

### What Vulcan has today (7.3)

`vulcan-core/src/extraction.rs` runs one configured command per attachment whose extension is
listed in `[extraction]`, during scans. Reading it and `scan.rs` end to end (the first 9.37 box)
gives:

- **Dispatch and trust.** One command with `{path}`, `{relative_path}` and `{extension}`
  placeholders; extensions are matched case-insensitively. An untrusted vault's shared config
  loses its `[extraction]` section (`remove_untrusted_executable_overrides` in
  `config/mod.rs`, tested by `scan_ignores_untrusted_shared_extraction_commands`); the local and
  device layers and trusted vaults keep it.
- **Bounds.** A fixed 30 s timeout (`EXTRACTION_TIMEOUT`, not configurable) that kills the
  process (and, on Windows, its tree); stdout capped by `max_output_bytes`; stderr capped at
  64 KiB. Each is unit-tested.
- **Output.** UTF-8 text, normalized and chunked with the note chunker, written to FTS and, when
  embeddings are configured, embedded like note chunks (see the extraction fixture in
  `vector.rs` tests). No page, coordinate or provenance information survives.
- **Invalidation.** `attachment_index_version` hashes `EXTRACTION_VERSION` and the serialized
  `[extraction]` config. A changed command line re-extracts; an upgraded tool, OCR language
  pack or model behind the same command line does not.
- **Failure.** Any extractor error becomes `ScanError::AttachmentExtraction` and aborts the scan.
  Checked on 2027-01-01 with `command = "false"` and one `.pdf`: `vulcan scan` exits 1 with
  `attachment extractor `false` failed with exit code 1`, and so does `vulcan search`, because
  its automatic scan hits the same error. One unreadable, encrypted or slow PDF therefore blocks
  every scanning command in the vault until the file or the config is removed. There is no
  per-file outcome, no `doctor` finding, and no record of which file failed beyond the message.
- **Documentation.** The config reference and a commented example in `default_config.toml`
  (`pdftotext` for PDFs, `tesseract` for images) are all; no guide page states what the feature
  does and does not claim.

### What BlobForge produces

BlobForge (github.com:tionis/BlobForge, README, DESIGN.md, TODO.md and `docs/`, read at its
current `main`) is a coordinated conversion service: a SQLite coordinator with immutable
BLAKE3-addressed sources and artifacts, recipe workers (local Marker 1 with PDF enrichment,
Docling, hosted Mistral OCR and Datalab, Unlimited-OCR canaries), and an offline
`blobforge convert document.pdf` that writes one validated `.mdaf` without the coordinator.

- **It emits MDAF.** Every recipe is required to produce a shared-builder MDAF that passes both
  BlobForge's and Vulcan's validation (TODO.md); `blobforge download --mdaf -o ./references/`
  exists for Vulcan's `artifact import`. Legacy ZIP outputs were migrated to MDAF.
- **It already did the tool evaluation 9.37 proposes.** `docs/converter_evaluation.md`,
  `converter_benchmark_results.md`, `local_converter_evaluation.md`, `unlimited_ocr_evaluation.md`,
  `table_output_strategy.md` and the Phase 0 scoring rubric and adjudication set compare
  extraction quality, tables, hierarchy, cost and runtime across extractors, with
  versioned recipes and provenance (`conversion_provenance.md`).
- **Scope limits.** Ingestion is PDF-only today; sources carry media types so image, audio and
  video work can be added without PDF workers claiming it. Neither BlobForge nor anything else in
  the stack validates PDF/A conformance, and no note in Grimoire or either repository names a need
  for it.

### What geth takes

The Sync Study of 2026-11-17 and the Data Platform decisions (Grimoire
`wiki/Architecture/Content Store Research/Sync Study 2026-11-17.md`, `wiki/Architecture/Data
Platform.md`) make geth the owner of vaults, replication, identity and large-collection storage,
with Vulcan as the knowledge layer over a directory of files. The roadmap mirrors this: 10.9
(managed directories and large document and media collections), 12.20 (selective
materialization) and design document §4.7 are on hold, and "large document and media collections
move to geth". The Data Platform note lists BlobForge as a future client of geth's local API.
Extraction at collection scale (daemon job queues for expensive OCR, retries, throughput and
memory budgets over thousands of scans) is therefore either BlobForge's (conversion) or geth's
(collection), not Vulcan's.

### What is left for Vulcan

A vault that holds a handful of PDFs or screenshots next to its notes still benefits from
"find this text in my attachments" without a conversion service. That is what 7.3 ships, and it
should be safe to turn on: a bad file must not lock the vault, the user should see which files
produced nothing and why, and a tool upgrade should be able to force re-extraction. None of that
needs a corpus, a tool bake-off or a new dependency.

## Per-item proposal

The twelve 9.37 items, in roadmap order.

| # | Item (short) | Proposal | Reason |
|---|---|---|---|
| 1 | Audit the extraction path end to end | **Keep, done here** | The audit above answers it; tick it when Eric accepts this document. |
| 2 | Synthetic PDF/A and scanned-PDF evaluation corpus | **Cut** | Corpus-based quality work is BlobForge's (Phase 0 adjudication set, converter evaluations). Vulcan's path only needs fixture tests with stub extractors, which exist. |
| 3 | Capability matrix (storage, PDF/A identification and validation, text, OCR, layout, citation, conversion) | **Narrow** | Replace with a short guide section stating the supported claims: bytes preserved as canonical; best-effort text from a configured command feeds search and vectors; no PDF/A identification or validation, OCR quality, layout, page citation or conversion, for which use an MDAF producer and `artifact import`. |
| 4 | Reconcile lightweight derivation and MDAF import in design and docs | **Keep, small** | One paragraph in design document §4.4 and the same guide section: the two paths and when to use which. |
| 5 | Evaluate external tools and integration shapes | **Cut** | Done in BlobForge (see above); Vulcan stays extractor-neutral, so it has no tool to choose. |
| 6 | Rebuildable extraction state and diagnostics (outcome, extractor identity, cache key) | **Narrow** | Record a per-attachment outcome (`success`, `no_text`, `failed`, `timed_out`, `output_too_large`, `tool_missing`) and message in the cache and surface failures in `doctor` and the scan summary. Drop page coverage and provenance links; those belong to MDAF. Stale text after a failed refresh: drop it (simplest rebuildable rule), and show the failure. |
| 7 | Cache invalidation rules (tool and model versions, language packs, chunking) | **Narrow** | Add an optional `extraction.cache_key` string hashed into `attachment_index_version`, so a user can force re-extraction after a tool upgrade; chunking changes already reindex. No tool-version probing. |
| 8 | Scan and job semantics (budgets, cancellation, retries, daemon jobs) | **Narrow** | A failed extraction becomes a per-file diagnostic instead of aborting the scan (the one real defect found), and the timeout becomes configurable (`extraction.timeout_seconds`, default 30). Cut retries, cancellation and daemon job placement: large collections are geth's, and a slow command is the user's to bound. |
| 9 | Threat model for hostile files and executable config | **Narrow** | Record the current posture in the guide section (untrusted shared config is dropped; bounded output and time; the command runs with the user's rights and sees hostile bytes, so sandboxing is the command's job). Cut multi-tenant daemon analysis with the daemon job work. |
| 10 | Privacy of extracted text with remote embeddings | **Keep, small** | Attachment chunks are embedded like note chunks. State that in the guide section and check that vector path exclusions apply to attachments as they do to notes; add a test if they do not. |
| 11 | Prototypes measuring quality, throughput, memory | **Cut** | Nothing left to measure once 2, 5 and the daemon half of 8 are cut. |
| 12 | Decision record and follow-on plan | **Keep, done here** | This document is the decision record once accepted; the follow-on plan is the narrowed items 3, 4 and 6 to 10. |

If Eric accepts, the follow-on lands as one Phase 7 hardening item (say 7.3's "extraction
failures are per-file diagnostics with a recorded outcome, a configurable timeout and a cache key,
and a guide page states its claims") with tests and a skill-impact review, and 9.37 is closed with
the cut items marked `[-]` and a pointer here.

## Keep as is, or cut entirely?

- **Keep as is** would spend a corpus build, a tool evaluation and prototypes on questions
  BlobForge has answered and on collection-scale concerns geth is to own, and it would still not
  fix the scan-abort defect until its decision record lands.
- **Cut entirely** would leave that defect, a silent staleness rule, and undocumented claims in a
  shipped feature. The narrowed items are small and local.

Narrowing is the recommendation.
