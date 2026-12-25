# Performance

Vulcan's performance model is built around cheap incremental rescans and rebuildable derived indexes.

## Current tuning

- Incremental `scan` skips unchanged files by `mtime` + size and verifies with `blake3` only when needed.
- No-op incremental scans skip link re-resolution and FTS rewrites entirely.
- SQLite runs in WAL mode with a configured `busy_timeout`.
- Vector indexing batches work by provider `max_batch_size` and keeps cluster state derived.
- The watcher coalesces filesystem events before triggering a new incremental scan.

## Benchmarking

### DataviewJS rendering

`scripts/benchmark_dataviewjs.sh` generates a journal vault with
`scripts/generate_dataviewjs_vault.py` (daily notes with frontmatter, time-log list items with inline
fields and nested children, tasks, and project notes) and times its dashboards with hyperfine:
a time report over `file.lists`, open tasks over `file.tasks`, a project table that calls `dv.page()`
per incoming link, and a mood summary with inline `$=` expressions, plus three dashboards that ask one task question
through DataviewJS, DQL, and a Tasks query. The vault holds no private data,
so the benchmark runs anywhere, sprites included.

```bash
BIN=target/release/vulcan BASE_BIN=/path/to/baseline/vulcan scripts/benchmark_dataviewjs.sh
```

With `BASE_BIN`, each binary renders its own copy of the vault (cache schemas may differ) and the
script warns when a dashboard renders differently in the two. Timings on a loaded machine vary
widely; compare user CPU time or rerun when the machine is quiet.

Test more than a couple of years of notes: people keep daily notes for a lifetime, about 18,250
notes in 50 years. `DAYS` takes several sizes, and the script reports each render's peak memory
and warns when a dashboard fails to render (out of memory or timed out) under the default limits:

```bash
DAYS="730 3650 18250" RUNS=2 BIN=target/release/vulcan scripts/benchmark_dataviewjs.sh
```

Costs grow linearly with the vault. On a 16-core machine with default settings (2026-11-29; peak
memory is the whole process's):

| Dashboard | 2 years | 10 years | 50 years |
|---|---|---|---|
| Time report (`file.lists`) | 0.58 s, 115 MB | 3.7 s, 416 MB | 14.6 s, 1.9 GB |
| Open tasks (`file.tasks`) | 0.46 s, 109 MB | 2.3 s, 383 MB | 11.5 s, 1.8 GB |
| Projects (`dv.page()` per link) | 0.62 s, 46 MB | 3.0 s, 79 MB | 15.6 s, 237 MB |
| Moods | 0.66 s, 120 MB | 3.4 s, 433 MB | 17.6 s, 2.0 GB |

A long-lived host (the daemon's REST and MCP `note_get`) keeps the page universe between
renders. `vulcan-app/tests/dataview_lifetime_benchmark.rs` times that path in process over a
generated vault: a cold render (a new host), the warm median with a retained universe, and the
median answer from the host's render cache once a first request has rendered the note. The
generator's three "Due" dashboards ask one question, open tasks due on one day, through
DataviewJS, DQL `TASK`, and a Tasks query, and the run fails unless all three list the same tasks:

```bash
scripts/generate_dataviewjs_vault.py /tmp/dv-50y --days 18250
VULCAN_DV_BENCH_VAULT=/tmp/dv-50y cargo test --release -p vulcan-app \
  --test dataview_lifetime_benchmark -- --ignored --nocapture --test-threads=1
```

At 50 years (enterprise, release, 2026-11-30; the first scan of the vault took 48 s):

| Dashboard | Cold | Warm (retained universe and notes) | After an edit | Cached |
|---|---|---|---|---|
| Time report (`file.lists`) | 13.7 s | 12.4 s | 14.1 s | 0.25 ms |
| Open tasks (`file.tasks`) | 10.3 s | 9.2 s | 11.1 s | 0.24 ms |
| Projects (`dv.page()` per link) | 16.4 s | 16.1 s | 16.2 s | 0.24 ms |
| Moods | 15.4 s | 14.1 s | 20.2 s | 0.25 ms |
| Due, DataviewJS | 9.9 s | 8.6 s | 9.9 s | 0.24 ms |
| Due, DQL `TASK` | 2.8 s | 1.1 s | 1.2 s | 0.25 ms |
| Due, Tasks query | 2.5 s | 1.2 s | 1.3 s | 0.27 ms |

"After an edit" is the first render once the newest journal note gained a line and was scanned,
as when someone writes in today's note with the dashboard open. The after-edit figures for the
time report, projects, and moods come from a run with other load on the machine and may read up
to a third high; the rest are from quiet runs.

For DataviewJS, keeping the universe saves only about a tenth: the time goes into running the
scripts over every page and list item, not into loading the index, and after an edit the universe
loads again. The Rust query routes read through the host's note session
(`NoteStoreSession`), which keeps hydrated notes across renders and, after a write, re-reads only
the notes it changed, so their first render after an edit costs what a warm one does. They answer
the task question seven to eight times faster than DataviewJS; what remained, about a second, was
building and filtering a row for each of the journal's 92,000 tasks. Since 2026-12-25 a note record
keeps its task objects and Tasks rows once built (`NoteDerived`), and the session keeps the records,
so only the notes a write changed build them again; DQL rows share the task objects until a command
changes them, and Tasks filters read fields without copying. Then, on a sprite (warm medians;
the first render after an edit in parentheses):

| Dashboard | Before | After |
|---|---|---|
| Due, DQL `TASK` | 1.51 s (1.71 s) | 0.24 s (0.33 s) |
| Due, Tasks query | 1.21 s (1.26 s) | 0.14 s (0.15 s) |

The "Inline" dashboard has no queries, only inline expressions reading the note and a project
note, a Meta Bind view, and an embed of that project. Renders without a note session load every
readable note to evaluate those (the HTML renderer did so for every render); a host's renders now
read the notes they reach through the session's snapshot, so they hydrate the note and the notes
its expressions dereference, and link resolution reads identities from the cache. At 50 years on a
sprite (8 vCPU, release, 2026-12-25, warm medians of three; `VULCAN_DV_BENCH_MODE=html` for HTML):

| Dashboard | Before | After |
|---|---|---|
| Inline, Markdown | 2.76 s | 0.13 s |
| Inline, HTML | 3.18 s | 0.13 s |
| Due, DQL `TASK`, HTML | 4.13 s | 1.61 s |

Renders without a session (the CLI, site builds, exports) still load every note once per
renderer, which a build of many notes shares.

Repeat views are what the render cache serves (`RenderCache` in `vulcan-app/src/routed/render.rs`,
used by the daemon's REST and MCP `note_get`). A render records what it read besides the index
(`vulcan_core::render_inputs`); the host keeps it unless it read the time of day, randomness, the
network, or host commands, and returns it while the store clock, configuration, permission profile,
request, time zone, and the files it read (the note, embeds, `.base` files, views, `CustomJS`
classes, `dv.io` reads) are unchanged, and, if it read today's date, on the same day. Checking a
kept render costs a quarter of a millisecond. Any write to the index renders every kept note
again on its next request, so the first view after a change pays the render in the table's
"After an edit" column. Invalidating only renders whose notes changed would not help these
dashboards: each reads the whole journal, so writing in today's note changes what it shows.

`vulcan lsp` keeps evaluated previews the same way: an editor session holds a note-store
session, the universes, and a `RenderCache` of each document's regions, keyed by the buffer's
hash, so redrawing an unchanged document costs a check of what it read. With
`VULCAN_DV_BENCH_MODE=editor` the lifetime benchmark times `EditorSession::render` on each
dashboard. At 50 years on a sprite (2026-12-25), repeated previews before → after:
Inline 2.2 s → 0.07 ms, Due DQL 4.4 s → 0.21 ms, Due Tasks 4.3 s → 0.08 ms. A first preview reads
through the session (Inline 2.4 s → 0.14 s; Due Tasks 7.4 s → 2.9-3.9 s on a warm disk).

The web wiki's note pages and hover previews (`app/api/<vault>/note` and `preview`) do the same:
the daemon's listener keeps, per vault, a note-store session, the universes, and a `RenderCache`
of rendered pages keyed by the note, the text rendered, the site, and the app's address
(`WikiRenders` in `vulcan-app/src/web_api/sites.rs`). With `VULCAN_DV_BENCH_MODE=html` the
lifetime benchmark also times the wiki's note route: a host without retained renders, then the
first and repeated views of one that keeps them. At 50 years on a sprite (2026-12-25):

| Dashboard | Without retained renders | First view | Repeated view |
|---|---|---|---|
| Inline | 2651 ms | 249 ms | 11.7 ms |
| Due DQL | 7726 ms | 3018 ms | 12.1 ms |
| Due Tasks | 4848 ms | 1119 ms | 11.4 ms |

A repeated view still reads the page's links, backlinks, outline, and file facts from the index
(about 11 ms); only the render is kept.

Most of the remaining time is JavaScript reviving list items (about 11 µs each, every step of it
for Dataview's object shapes) and parsing their JSON; Rust's share of reading every list item fell
below a quarter once items were written to JSON directly.

Under the earlier defaults (256 MB, 30 s) every dashboard failed at 50 years, and Moods already at 10.
In the runtime's heap a lazy page takes about 8 KB and a revived list item about 2.4 KB, so a script
that reads every list item of a 50-year journal (441,000 items) needs over 1 GB, which is why
`js_runtime.memory_limit_mb` defaults to 2048 and `js_runtime.default_timeout_seconds` to 120.

A site build or an export renders many notes with one renderer, and the DataviewJS sessions of
its notes share one page universe: the vault's index loads once and each note is hydrated once for
the whole operation instead of once per note that has a script
(`sessions_sharing_a_universe_load_and_hydrate_once`). Each session still has its own JavaScript
context, and a session with another permission profile loads its own universe.

Timings cannot run in CI, so deterministic tests count the work instead. The guards in
`vulcan-core/src/dataview_js/runtime/work_guards.rs` render the four dashboards on generated
journals of three sizes and check, per note, the Rust bytes allocated, the JSON values and bytes
handed to JavaScript, the notes hydrated, and the note files read, and the QuickJS heap bytes and
objects a kept page or list item takes. Each must stay under a bound about 30% above what was
measured and grow linearly; putting back the page copy removed in November 2026 trips them. Other
tests guard specific properties:
`file.lists` reads no note files once indexed (`file_lists_read_no_note_files`), a page's list items
are written once and shared between `lists`, `children`, and `tasks`
(`dataview_list_objects_by_index_write_each_item_once`, `lazy_page_fields_serialize_like_eager_pages`),
and note frontmatter loads from stored JSON (`note_frontmatter_comes_from_the_stored_json`).

### First scan at lifetime scale

The generated 50-year journal (`scripts/generate_dataviewjs_vault.py /tmp/dv-50y --days 18250`:
18,250 daily notes with about 24 list items each, 40 project notes, 594 MB of cache) is the scan
baseline. `scripts/benchmark_scan.sh` times a full rebuild and a no-op scan of any vault; the
first scan is an incremental scan of a vault without a cache (`rm .vulcan/cache.db*`, then
`vulcan scan`). On a sprite (8 vCPU, network-backed disk, release, 2026-12-25):

| Scan | Time |
|---|---|
| First scan (no cache), before the rollback journal below | 78-147 s, typically about 125 s |
| Full rebuild (`scan --full`) | 193 s |
| No-op incremental scan | 0.9 s |

Profiled by timing each step of the first scan's transaction (one run of 147 s):

| Step | Time |
|---|---|
| Parsing and writing the notes (`apply_incremental_scan`, about 480 notes a second) | 38.2 s |
| Property catalog | 0.4 s |
| Link resolution | 12.6 s |
| Full-text index rebuild | 13.1 s |
| Graph confidence | 1.4 s |
| Commit | 74.7 s |
| Scan checkpoint and the rest after the commit | 6 s |

The commit dominated and varied most: the transaction wrote about 600 MB through a 16 MB page
cache into the WAL, and SQLite's automatic checkpoint at the commit then copied all of it into the
database file, so the cache was written twice and read back once. The reference host scanned the
same vault in 48 s (2026-11-30).

A scan into a cache without documents now runs through a rollback journal instead of the WAL
(`CacheDatabase::with_journal_for_first_fill`). A rollback journal records only the pages the
database had when the transaction began, a few for an empty cache, so everything else goes
straight into the database file once; a crash or a stopped scan still rolls back to the empty
cache. Alternating the two on one release build on a sprite (2026-12-25, three runs each):

| First scan | Total | Commit |
|---|---|---|
| Through the WAL (before) | 118-125 s | 58-62 s |
| Through a rollback journal (after) | 55-59 s | 1.4-1.9 s |

What remains is parsing and writing the notes (about 40 s) and link resolution (about 12 s).

### mdbase App and script workloads

The accepted targets and measurement protocol are in the [MDB performance and native integration contract](specs/mdb/PERFORMANCE_AND_NATIVE_INTEGRATION.md#3-performance-acceptance-contract). Bounded warm local metadata queries target p95 below 50 ms and p99 below 100 ms; a direct CLI query with an existing index and normal unchanged-vault freshness checking targets p95 below 100 ms. These targets are not claims about the current binary. Cold/rebuild/reconciliation work, durable writes, and expensive query classes are measured separately. Follow the contract's fixture, permission, exact-result, concurrency, percentile, and work-counter requirements before claiming App-backend readiness.

Eligible mdbase queries are served from stat-proven indexed rows, and long-lived hosts can retain query sessions. After edits, the record cache refreshes record-local derivations incrementally by stat fingerprint and re-overlays only changed records when their identity facts are unchanged; other edits still recompute collection-wide overlays. Managed writes publish the record cache after commit. MDB.10 owns the remaining write budget and acceptance evidence; changing only the cache lookup call site is insufficient.

The target preserves Markdown/control files → incremental derivation → SQLite/indexed query execution. SQL lowering for the common type/path/scalar-filter/projection/order subset is part of the initial milestone. Canonical mdbase queries and explicitly collection-bound native equivalents must share physical-plan optimization and pass the same latency gates; native syntax is not a prerequisite for fast collection queries. Cross-frontend semantic evidence and SQL/index-use checks accompany timings. All managed collection writes use the same mdbase-validating Vulcan mutation services, with durable-write latency measured separately.

### Build configuration

Build a release binary first:

```bash
cargo build --release -p vulcan-cli --bin vulcan
```

## Binary size

Phase 9.19.14 measured the Linux x86_64 release binary using `stat`, `size`,
`strip`, `cargo tree`, and the built static archives. `cargo-bloat` was not
installed in the local environment, so dependency and archive inspection were
used instead of symbol-level breakdowns.

Current measurements:

- Default release build (`cargo build --release -p vulcan-cli`):
  `31,251,280` bytes on disk, `25,992,472` bytes after `strip`
- Stripping alone saves about `5.3 MB` on the default binary
- QuickJS adds about `2.2 MB` unstripped and `1.9 MB` stripped; that small cost
  is why it is always compiled in (the `js_runtime` feature was removed on
  2026-11-27)
- Narrowing `zip` to the `deflate` feature saves about `0.6 MB` compared with
  the previous build

Largest contributors identified during the investigation:

- Bundled SQLite from `rusqlite` (`libsqlite3.a`): about `3.2 MB`
- QuickJS (`libquickjs.a`): about `2.0 MB`
- `reqwest` + `rustls` remain a substantial intentional dependency, but are
  already fairly constrained (`default-features = false`, `blocking`, `json`,
  `rustls-tls`)

Findings:

- `vulcan-cli` must depend on `vulcan-core` with `default-features = false` so
  `cargo build -p vulcan-cli --no-default-features` actually removes the
  optional backends from the final binary.
- `zip` is now configured with `default-features = false` and `features = ["deflate"]`.
  Vulcan only reads and writes stored/deflated ZIP archives, so AES, `bzip2`,
  and `zstd` were unnecessary binary weight.
- `ratatui`, `rustyline`, bundled SQLite, and the network stack appear to be
  deliberate product tradeoffs rather than accidental binary bloat.

Benchmark a full scan and a no-op incremental scan:

```bash
./scripts/benchmark_scan.sh ~/path/to/vault
```

Benchmark keyword and hybrid search latency:

```bash
./scripts/benchmark_search.sh ~/path/to/vault dashboard
```

Benchmark vector queue, repair, and rebuild maintenance flows:

```bash
./scripts/benchmark_vectors.sh ~/path/to/vault
```

To include mutating vector operations in the benchmark run:

```bash
RUN_MUTATING=1 ./scripts/benchmark_vectors.sh ~/path/to/vault
```

For model migration benchmarks on a large vault:

1. Run `vectors index` once on the current model so the queue is empty.
2. Change `[embedding].model`, dimensions, or provider settings in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
3. Re-run `./scripts/benchmark_vectors.sh ~/path/to/vault` and compare `vectors queue status`, `vectors repair --dry-run`, and `vectors rebuild --dry-run`.
4. If you want end-to-end migration timings, rerun with `RUN_MUTATING=1`.

## Profiling

Linux `perf` example:

```bash
perf record --call-graph dwarf ./target/release/vulcan --root ~/path/to/vault scan --full
perf report
```

The main hot paths to watch are:

- Markdown parsing and chunk construction
- Link resolution when the graph changes
- FTS backfill or repair work after schema changes
- Embedding request batching and vector row writes during `vectors index`
- Large vector maintenance passes after provider/model changes
- Canvas JSON parsing and text node FTS indexing (Phase 18) — canvas files can be large; text node extraction and chunk creation should be profiled alongside Markdown parsing
- Post-FTS filter pipeline (Roadmap 9.6) — scope operators (`section:`, `line:`, `block:`), case-sensitive matching, and regex filtering run after FTS hits are collected; for broad queries with many hits, this post-filter pass may become the bottleneck

## Concurrency verification

The WAL/read-write serialization path is covered by the concurrent scan/move test:

```bash
cargo test concurrent_scan_and_move_produce_consistent_state --workspace -- --nocapture
```

For watcher throughput, run `watch` against a large vault and save many files in a burst; the watcher should emit a single coalesced update per burst rather than one scan per event.
