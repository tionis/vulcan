# SilverBullet resolution fixture

`resolve_path_fixture.json` is copied byte for byte from SilverBullet 3.0.1
(upstream tag `3.0.1`, commit `1a4e3ad61b2ae696cdb33790a7282b5a30a5e63d`),
`plug-api/lib/resolve_path_fixture.json`. Upstream runs it against both its
TypeScript resolver (`plug-api/lib/resolve_path.test.ts`) and its Rust twin
(`server/src/link_resolve.rs`); `vulcan_core::silverbullet::resolve` runs it
too, so the three cannot drift. Copy the file again at every re-pin.

SilverBullet is distributed under the MIT licence (upstream `LICENSE.md`, quoted verbatim):

> Copyright 2022, Zef Hemel
>
> Permission is hereby granted, free of charge, to any person obtaining a copy of
> this software and associated documentation files (the "Software"), to deal in
> the Software without restriction, including without limitation the rights to
> use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
> the Software, and to permit persons to whom the Software is furnished to do so,
> subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
> FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
> COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
> IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
> CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
