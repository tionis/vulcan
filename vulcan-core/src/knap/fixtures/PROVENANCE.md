# Knap portable rendering fixtures

`render.json` is copied byte for byte from Knap (github.com/obsidianmd/knap) at commit
`0160089887642f27579de868ee75eb43fdf40cc8` (2026-10-02, package version 0.6.0 plus six commits;
the fixtures were added after the 0.6.0 tag), `compat/fixtures/render.json`, fixture format
version 1, preset `standard`, 188 cases. Its SHA-256 is
`a7c011908343cf34c3c1a07d282349b8bc97f03d130f21f4f87ced35466ad152` and its BLAKE3, which the
harness checks, `0336dc71f634a9f025a71195e045e1aa4967fb77402ac1a5ebbb6556c0bf1c90`. Upstream's
own runner (`tests/portable-compatibility.test.ts`) passed all 188 cases at that commit when it
was reviewed on 2027-01-01. The format and the rules for consuming it are upstream's
`compat/fixtures/README.md`; `docs/design/knap.md` records what Vulcan takes from them.

`skips.toml` is Vulcan's own: the cases of `render.json` the harness in `../conformance.rs` does
not expect to pass yet, each with its reason.

`vulcan.json` is Vulcan's own set of cases in the same format (IDs under `vulcan/`). Its templates
and variables are Vulcan's; its `expected` results are upstream's, produced by
`regenerate-vulcan.mts` with upstream's engine and standard filters at the pinned commit. Rerun
that script after editing a case or at a re-pin, and review any changed result. Copy `render.json` again at every re-pin, update the commit, date, case count,
and checksum here and in `../mod.rs`, and review the diff of the cases as a compatibility change.

Knap is distributed under the MIT licence (upstream `LICENSE`, quoted verbatim):

> MIT License
>
> Copyright (c) 2026 Obsidian
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.
