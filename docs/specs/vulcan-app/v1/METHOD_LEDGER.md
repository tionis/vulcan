# Vulcan App v1 method-to-gate ledger

Status: Gate A implementation artifact required by `IMPLEMENTATION_CONTRACTS.md` §7. It maps every App API v1 method in `SPEC.md` §7 to its typed discriminator, the roadmap gate (Phase 19.19) that first enables it, and its authorization mapping. It is not permission to add methods: the registry is closed, a method without a mapping or schema stays blocked, and every method returns `unsupported_feature` until its gate ships its request, success, and error fixtures and implementation. Gates A, B, and F enable no methods: A and B are package format and substrate work that executes no code, and F adds a runtime for methods that earlier gates enable.

The machine-readable source is `vulcan-core/src/vault_app/ledger.rs` (`AppApiMethod`, `MutationOperationKind`, `StoreAdminOperationKind`, `GATE_A_EVIDENCE`); its tests check that the registry equals the `SPEC.md` §7 table and that this file renders it.

Every method additionally validates the caller or session, installation, instance, entrypoint request, runtime ceiling, and current canonical policy, and rechecks revocation before committing side effects (`IMPLEMENTATION_CONTRACTS.md` §2). The authorization column lists only what each method adds.

## Methods

| Method | Gate | Authorization |
| --- | --- | --- |
| `app.context` | C | own instance's non-secret metadata |
| `app.features` | C | own instance's declared and available features |
| `app.instance.get` | C | own instance's non-secret metadata |
| `app.log` | C | none; redacted, bounded, invocation-local |
| `settings.describe` | D | app.settings.read (keys, targets) |
| `settings.get` | D | app.settings.read (keys, targets) |
| `settings.plan` | D | app.settings.read + app.settings.write (keys, targets) |
| `settings.apply` | D | app.settings.read + app.settings.write (keys, targets) |
| `functions.invoke` | E | app.functions.invoke (same instance; callee requests intersected) |
| `runtime.clock` | E | runtime.clock |
| `runtime.random` | E | runtime.random |
| `notes.list` | C | vault.notes.read (paths, tags, types) |
| `notes.get` | C | vault.notes.read (paths, tags, types) |
| `notes.render` | C | vault.notes.read (paths, tags, types) |
| `content.render` | C | none for supplied content; an authorized blob handle otherwise |
| `query.run` | C | vault.query + path-read filtering |
| `query.search` | C | vault.search + path-read filtering |
| `query.graph` | C | vault.graph + path-read filtering |
| `tasks.list` | C | vault.tasks.read (paths, tags, types) |
| `tasks.get` | C | vault.tasks.read (paths, tags, types) |
| `mutations.plan` | D | operation-specific vault.{notes,tasks,artifacts}.{write,delete}; store write for canonical SQL and MDB |
| `mutations.apply` | D | the plan's grants, rechecked before commit |
| `mutations.status` | D | plan ownership |
| `stores.get` | D | app.stores.read (stores) |
| `stores.kv.get` | D | app.stores.read (stores) |
| `stores.kv.scan` | D | app.stores.read (stores) |
| `stores.kv.transact` | D | app.stores.write (stores); private stores only |
| `stores.sql.query` | D | app.stores.read (stores) |
| `stores.sql.transact` | D | app.stores.write (stores); private stores only |
| `stores.mdbase.collections` | D | app.stores.read + visible collection reads |
| `stores.mdbase.types` | D | app.stores.read + visible collection reads |
| `stores.mdbase.contracts` | D | app.stores.read + visible collection reads |
| `stores.mdbase.schema` | D | app.stores.read + visible collection reads |
| `stores.mdbase.views` | D | app.stores.read + visible collection reads |
| `stores.mdbase.read` | D | app.stores.read + visible record reads |
| `stores.mdbase.query` | D | app.stores.read + vault.query + visible record reads |
| `stores.mdbase.plan` | D | app.stores.read + app.stores.write + affected note writes/deletes |
| `stores.blob.put` | D | app.stores.write (stores) |
| `stores.blob.get` | D | app.stores.read (stores) |
| `stores.blob.list` | D | app.stores.read (stores) |
| `stores.admin.plan` | D | app.stores.admin (stores) + applicable vault authority |
| `stores.admin.apply` | D | app.stores.admin (stores) + applicable vault authority |
| `artifacts.get` | C | vault.artifacts.read (paths, media_types) |
| `artifacts.list` | C | vault.artifacts.read (paths, media_types) |
| `artifacts.read` | C | vault.artifacts.read (paths, media_types) |
| `processors.capabilities` | H | processors.use (processors, operations) |
| `processors.plan` | H | processors.use (processors, operations) |
| `processors.submit` | H | processors.use + network or named adapter authority; a plan and idempotency key |
| `processors.status` | H | processors.use + ownership |
| `processors.cancel` | H | processors.use + ownership |
| `processors.fetch` | H | processors.use + ownership |
| `processors.validate` | H | processors.use; canonical import also needs mutation grants |
| `sessions.create` | D | app.sessions.manage (stores) |
| `sessions.join` | D | app.sessions.join (stores) |
| `sessions.heartbeat` | D | app.sessions.join (stores) |
| `sessions.snapshot` | D | app.sessions.join (stores) |
| `sessions.command` | E | app.sessions.join for participant commands; app.sessions.manage for manager transitions |
| `sessions.leave` | D | app.sessions.join (stores) |
| `jobs.enqueue` | E | jobs.enqueue (functions) |
| `jobs.get` | E | owned jobs |
| `jobs.cancel` | E | owned jobs |
| `jobs.progress` | E | the currently executing host-bound job |
| `jobs.schedule.plan` | E | jobs.schedule (functions) |
| `jobs.schedule.apply` | E | jobs.schedule (functions) |
| `events.subscribe` | D | events.subscribe (events, paths, media_types) |
| `events.unsubscribe` | D | owned subscription |
| `network.fetch` | H | network.fetch (domains) |
| `secrets.invoke` | H | secrets.use (secrets, domains, operations) + host-owned origin-bound adapter |
| `tools.list` | E | tools.call (tools); visible registry only |
| `tools.call` | E | tools.call (tools) |
| `publication.plan` | G | publication.write (paths) + source reads |
| `publication.apply` | G | publication.write (paths) + source reads |

## Gate A evidence

| Artifact | Status |
| --- | --- |
| Package format and validator unit tests (`vulcan-app-package`) | passing |
| Strict ZIP reader vectors (`examples/zip-profile/`) | passing |
| Fuzz targets `app_package` and `app_manifest` | passing |
| Method registry checked against the `SPEC.md` §7 table | passing |

The fuzz targets ran without a finding in the hardening workflow's fuzz job, Hardening run 53263870619 (2027-01-02), for 20 seconds each, `app_package` seeded with the strict ZIP reader vectors. That job is a smoke pass on dispatch, not sustained fuzzing; `docs/hardening.md` covers longer runs.

## Typed operation discriminators

`mutations.plan` (Gate D) accepts versioned typed operations in these families, never raw CLI strings or generic host commands: `note`, `task`, `artifact`, `mdbase`, and `canonical_sql`. `stores.admin.plan` (Gate D) accepts `install`, `migrate`, `reset`, `archive`, and `delete`. Each operation's discriminator and request, report, and error fixtures join the generated registry before it is enabled.

## Assignment notes

The specification names the gates' scope but not every method's gate; these assignments take the narrower reading and are open for review:

- Gate C is the read-only bridge: app metadata, note/task/artifact reads, rendering, and the query family. The Gate C example demos need only a subset; the rest stay disabled until their fixtures pass.
- `settings.*` waits for Gate D with durable data, including `describe` and `get`.
- `runtime.clock` and `runtime.random` wait for Gate E: they serve the QuickJS and WASM runtimes, which have no ambient clock or randomness.
- Live sessions split as `IMPLEMENTATION_CONTRACTS.md` §6 says: the host substrate (`create`, `join`, `heartbeat`, `snapshot`, `leave`) in Gate D, app reducers behind `sessions.command` in Gate E.
- All of `jobs.*` waits for Gate E, with executable jobs; Gate D builds the retained-job records without an App API surface. `events.*` is Gate D's event substrate.
- The operation discriminator names are this ledger's proposals for the families the contracts name.
