# Fuzzing

Use [`cargo-fuzz`](https://github.com/rust-fuzz/cargo-fuzz) from the repository root:

```bash
rustup toolchain install nightly
cargo +nightly install cargo-fuzz --locked --version 0.13.2
cargo +nightly fuzz run parser
cargo +nightly fuzz run frontmatter
cargo +nightly fuzz run links
cargo +nightly fuzz run chunker
cargo +nightly fuzz run dql
cargo +nightly fuzz run expression
cargo +nightly fuzz run tasks
cargo +nightly fuzz run config
cargo +nightly fuzz run collab_update --features collab
mkdir -p fuzz/corpus/app_package && cargo +nightly fuzz run app_package fuzz/corpus/app_package docs/specs/vulcan-app/v1/examples/zip-profile
cargo +nightly fuzz run app_manifest
```

`cargo-fuzz` uses nightly-only sanitizer flags (`-Zsanitizer=address`). If you run it from the repo root on the stable toolchain, it will fail with the exact `the option 'Z' is only accepted on the nightly compiler` error you saw.

If you prefer not to spell out `+nightly`, the `fuzz/` subdirectory pins nightly via `fuzz/rust-toolchain.toml`, so this also works:

```bash
cd fuzz
cargo fuzz run parser
```

Each target exercises a user-authored text surface through the public API:

- `parser`, `frontmatter`, `links`, `chunker`: Markdown document ingestion
- `dql`: Dataview query tokenization and parsing
- `expression`: expression parser
- `tasks`: Tasks query parser
- `config`: `.vulcan/config.toml` validation
- `app_package`: raw Vulcan App `.vapp` bytes through the complete package validation boundary (strict ZIP profile, manifest, bijection, streamed digests, packaged schemas, signatures); accepted packages must read every payload back. Seed it with the strict ZIP reader vectors in `docs/specs/vulcan-app/v1/examples/zip-profile/`
- `app_manifest`: `manifest.json` bytes through strict canonical JSON, schema, and semantic validation; accepted manifests must round-trip to their exact bytes
- `collab_update`: untrusted co-editing (Yjs v1) updates through the pre-parser and identity checks, then `yrs`; an admitted update must apply without leaving pending items. It needs `vulcan-app`, so it is behind the `collab` feature; the other targets build against `vulcan-core` and `vulcan-app-package`

When a target finds a crash or panic:

1. Minimize it with `cargo +nightly fuzz tmin <target> <artifact>` from the repo root, or `cargo fuzz tmin <target> <artifact>` from inside `fuzz/`.
2. Reproduce it locally.
3. Promote the minimized input into a unit test or fixture regression before closing the issue.

See [`docs/hardening.md`](../docs/hardening.md) for the full local and CI hardening workflow.
