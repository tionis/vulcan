# Attachment text extraction

A vault that keeps a few PDFs, scans, or screenshots next to its notes can make their text
searchable without a conversion service. `[extraction]` names one command that Vulcan runs on
every attachment with a listed extension during scans; whatever the command prints becomes
search chunks (and vectors, when embeddings are configured) for that attachment.

```toml
# .vulcan/config.local.toml
[extraction]
command = "sh"
args = ["-c", "case \"$2\" in pdf) pdftotext \"$1\" - ;; png|jpg|jpeg|webp) tesseract \"$1\" stdout ;; *) exit 0 ;; esac", "sh", "{path}", "{extension}"]
extensions = ["pdf", "png", "jpg", "jpeg", "webp"]
max_output_bytes = 262144   # more output is refused and recorded as output_too_large
timeout_seconds = 30        # a slower run is killed and recorded as timed_out
# cache_key = "pdftotext-24.02"  # change it after upgrading a tool to extract again
```

`{path}` is the attachment's absolute path, `{relative_path}` its vault path, and `{extension}`
its lower-case extension; extensions match case-insensitively. Each key is listed in the
[configuration reference](../reference/config.md).

## What it does, and what it does not

Supported:

- The attachment's bytes stay canonical and are never modified, moved, or rewritten.
- Best-effort plain text from the configured command, normalized and chunked like a note, feeds
  `vulcan search`, search filters, and vector search.
- A per-file outcome for every covered attachment, recorded in the cache and reported by scans
  and `vulcan doctor` (see below).

Not supported, by design:

- No PDF/A identification or validation.
- No judgment of OCR or layout quality: the text is whatever the command printed.
- No page numbers, coordinates, or citations back into the source; search hits point at the
  attachment as a whole.
- No conversion into canonical Markdown notes.

Vulcan stays extractor-neutral: it ships no extractor and does not probe tool versions.

## Lightweight extraction or MDAF import

The two paths answer different needs. Use `[extraction]` when the text only has to be found:
the attachment remains the document, and the derived text lives in the rebuildable cache. Use
a Markdown Artifact Format producer (such as BlobForge, or any converter that writes MDAF) and
`vulcan artifact import` when the content should become notes: reviewed Markdown with headings,
links, assets, and source locators back to pages or regions, with the producer's provenance
kept in the artifact (see [importing evidence-preserving Markdown artifacts](../cli.md#importing-evidence-preserving-markdown-artifacts)).
Large collections and expensive OCR pipelines belong to such a producer, not to scans.

## Outcomes and failures

Every attachment the command covers gets one recorded outcome when it is indexed:

| Outcome | Meaning |
|---|---|
| `extracted` | Text was indexed. |
| `no_text` | The command succeeded without printing text. |
| `failed` | A non-zero exit, a signal, output that is not UTF-8, or an I/O error. |
| `timed_out` | The run passed `timeout_seconds` and was killed (with its process tree on Windows). |
| `output_too_large` | The command printed more than `max_output_bytes` (or 64 KiB on stderr). |
| `tool_missing` | The command could not be found. |

A failure never stops a scan. The attachment is indexed without text, any text from an earlier
extraction is dropped rather than left stale, `vulcan scan` lists the file under
`extraction_failures` with its outcome and message, and `vulcan doctor` keeps listing it under
`extraction_failures` (codes `extraction-failed`, `extraction-timed-out`,
`extraction-output-too-large`, `extraction-tool-missing`) until a scan extracts it.

An unchanged attachment is not retried on every scan. It is extracted again when its bytes
change, when the `[extraction]` section changes (the command, its arguments, the limits, or
`cache_key`), or on `vulcan scan --full`. Setting or changing `cache_key` is the way to
re-extract everything after upgrading a tool, an OCR language pack, or a model behind the same
command line.

## Hostile files and executable configuration

What Vulcan guarantees today:

- The shared `.vulcan/config.toml` of an untrusted vault cannot set `[extraction]`: the section
  is dropped with a diagnostic, so cloning or syncing a vault never makes Vulcan run a command
  its author chose. `config.local.toml`, a device layer, and the shared config of a vault you
  trusted with `vulcan trust` can set it.
- Each run is bounded in time (`timeout_seconds`) and output (`max_output_bytes` on stdout,
  64 KiB on stderr); past either bound the process is killed and the outcome recorded.
- The command gets its arguments directly, without a shell, unless you configure one (as the
  example above does).

What it does not do: the command runs with your user's rights and reads the attachment's bytes,
which may be hostile (a crafted PDF or image aimed at the parser). Vulcan does not sandbox it.
If you extract text from files you did not create, confining the extractor (a container,
`bwrap`, `firejail`, a dedicated user) is the command's job; point `command` at such a wrapper.

## Privacy with remote embeddings

Attachment chunks are embedded like note chunks. When `[embedding]` points at a remote
provider, `vulcan vectors index` sends the extracted text of every covered attachment to it.
There is no embedding-specific path exclusion: to keep an attachment's text away from a remote
provider, leave its extension out of `extraction.extensions`, or keep the file out of the index
altogether with a `.gitignore` or `.ignore` rule (which also removes it from search and the
graph).
