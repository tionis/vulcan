# SilverBullet starter pages

These files are the pages `silverbullet setup` writes into a new space, copied
byte for byte from SilverBullet 3.0.1
(`silverbullet 3.0.1-0-g1a4e3ad6-2026-11-26T10-51-36Z`, upstream commit
`1a4e3ad6`), generated on 2026-11-30 with:

```sh
silverbullet setup --admin <user:pass> --space notes --at / \
  --space-folder <space> <data>
```

The journal page's name is the date the release wrote into it. To refresh the
fixture at a re-pin, run the same command against the new release and copy
`index.md`, `Journal/*.md`, and `Library/Config.md`.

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
