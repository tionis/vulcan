---
name: web-research
description: Search the web, fetch article content into a vault-oriented workflow, and archive the external links notes cite.
version: 4
tools:
  - web_search
  - web_fetch
  - note_create
  - note_append
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Web Research

## When to Use This Skill

Use this skill when external web material needs to be summarized or incorporated into notes.

## Recommended Flow

<!-- vulcan:cli -->
- Start with `web search` to narrow the candidate set.
- Fetch only the pages that matter instead of crawling broadly.
- Use article extraction when the page is readable prose; fall back to raw or generic fetch modes for technical content.
- Save the synthesis into a note instead of leaving the result ephemeral.
- To protect cited sources against link rot, run `web archive --note <path> --dry-run`, then without `--dry-run`: it records a Wayback Machine snapshot after each external link. Use `--mode lookup` when captures are not wanted or no Save Page Now keys are set. A vault that used Obsidian's Wayback Archiver plugin can bring its profiles over with `config import wayback-archiver --dry-run`, then `--apply`.
<!-- /vulcan:cli -->
<!-- vulcan:mcp -->
- Start with `web_search` to narrow the candidates.
- Fetch only the pages that matter with `web_fetch`; use article extraction for readable prose and raw or generic modes for technical content.
- Save the synthesis into a note with `note_create` or `note_append` instead of leaving it in the conversation.
<!-- /vulcan:mcp -->

## Guardrails

- Do not fetch many pages before narrowing the search space.
- Web results are outside the vault’s source-of-truth model. Summaries should capture provenance clearly.
- If the task is mostly vault lookup with one external citation, keep the web step minimal.
- `web archive` asks external archives to capture pages: preview with `--dry-run` (which contacts nobody), narrow it with a query, `--note`, or `--url`, and leave entries reported as `mismatched`, `ambiguous`, or `conflict` for the user instead of editing them by hand.

## Example Moves

- Search for release notes, fetch the most relevant article, then append a short summary to a project note.
- Use `web fetch` in markdown mode for an article and raw mode for a machine-readable payload.
- Combine one web result with existing vault notes rather than replacing the vault workflow with browsing.
