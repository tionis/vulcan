# Asset localization

Notes clipped from the web, pasted from HTML, or written with `data:` images depend on files
Vulcan does not have. `vulcan assets localize` stores those images in the vault as ordinary
attachments and points the notes at them, so the vault stays readable offline, exportable, and
independent of the original servers.

```bash
vulcan assets localize --dry-run          # list what would be downloaded or decoded
vulcan assets localize                    # every note
vulcan assets localize 'from notes where file.path starts_with "Clippings/"'
vulcan --output json assets localize --no-commit
```

The optional query (or `--query-json` with a JSON note query) selects the notes; without one,
every note is checked.

## What is localized

- Markdown images, `![alt](https://host/image.png "title")`, and wiki embeds of URLs,
  `![[https://host/image.png|300]]` (the size suffix stays).
- HTML `<img src="...">` and every candidate of `srcset` on `<img>` and `<source>`.
- `data:` images, base64 or percent-encoded (turn off with `data_images = false`).
- Frontmatter values of the keys in `frontmatter_fields` (default `banner`, `cover`, `image`,
  `thumbnail`): a bare URL becomes `"[[path]]"`, a `![[url]]` embed keeps its form. `"*"` selects
  every key except `source` and `url`, limited to URLs with an image extension.

Code spans, code blocks, math, `%%` comments, HTML comments, and ordinary links (`[text](url)`)
are left alone. Reference-style images (`![alt][ref]`) are not rewritten.

## Where files go and what they are called

```toml
[assets.localize]
folder = "_resources/{note}"   # unset: links.attachment_folder
name = "{hash:16}"             # the default
```

`folder` is read like `links.attachment_folder`: `.` or empty is the vault root, `./img` is a
folder below the note's own folder, anything else is a vault path. `{note}` expands to the note's
file name without `.md`, which gives a folder per note.

`name` is the file name without extension. `{hash}` is the BLAKE3 hash of the bytes (`{hash:N}`
its first N hex digits), `{source}` the file name the URL ends in, `{note}` the note's name. The
default names a file by its content, so localizing twice, or the same image in two notes of one
folder, gives one file.

The extension comes from the bytes: a file is accepted only when it starts like PNG, JPEG, GIF,
WebP, BMP, ICO, TIFF, AVIF, HEIC, or SVG. A URL ending in `.png` that serves a JPEG is saved as
`.jpg` with an `extension_mismatch` diagnostic, and a `Content-Type` that disagrees with the bytes
gives `content_type_mismatch`. Bytes are stored as downloaded; nothing is converted or recompressed
(see [converting images](#converting-images) for doing that on request).

A path is never reused for different bytes. When a file exists at the planned path, or one that
differs only in letter case or Unicode normalization (which collide on macOS and Windows), the
name gets `-1`, `-2`, ... until it is free; the report lists each collision. A file with the same
bytes at the planned path is reused instead of duplicated.

## Safety

Localizing changes notes only after their files exist. Each file is written through a synced
staging file, published by rename, and read back against its hash; then the references whose file
exists are rewritten in one batch, which refuses notes edited since they were read. A failed
download keeps its remote reference. An interruption leaves either the original reference or a
complete, verified file, never a reference to a partial one. Localization never deletes anything.

Downloads:

- run only when `vulcan assets localize` runs without `--dry-run`; scans, `doctor`, exports, site
  builds, rendering, and the daemon never download;
- need the permission profile's network grant (and its domain list) for the URL and for every
  redirect hop, checked before anything is sent there;
- refuse hosts that resolve to loopback, private, link-local, or other non-public addresses, and
  connect to the address that was checked;
- refuse plain `http://` unless `https_only = false`, and URLs with embedded credentials;
- follow at most `max_redirects` redirects, stop at `max_bytes` whether or not the server declares
  a length, time out after `timeout_seconds`, retry 429, 5xx, and connection failures `retries`
  times with backoff, and run `concurrency` at a time;
- can be limited to `allowed_domains`, and `exclude_urls` patterns keep matching URLs remote;
- report URLs without their query strings, which may carry tokens.

`allow_private_addresses = true` lifts the address rule for a device that localizes from its own
network. It is honored in `config.local.toml`, a device layer, or the shared config of a trusted
vault (`vulcan trust`), never in the shared config of an untrusted one.

## After localization

Localized images are ordinary attachments: `doctor` checks their embeds, moves and renames
rewrite the Markdown, embed, and frontmatter references to them, and exports, site builds,
Outline publishing, and attachment extraction pick them up like any other attachment. Vulcan does
not track HTML links in the graph (a parse diagnostic says so), so a move does not rewrite an
`<img src>`, and `doctor` may list an image only HTML uses as an orphan; `assets orphans` and
`assets dedupe` check HTML references themselves and leave such files alone.

## Duplicates and orphans

Localization never deletes anything. Two separate commands clean up afterwards:

```bash
vulcan assets duplicates            # groups of attachments with identical bytes
vulcan assets dedupe --dry-run      # the rewrites and removals it would make
vulcan assets dedupe
vulcan assets orphans               # attachments nothing links or embeds
vulcan assets orphans --trash --dry-run
vulcan assets orphans --trash
```

`dedupe` keeps, per group, the most referenced copy (then the shortest path), rewrites every link
and embed of the other copies to it the way a move rewrites links, and only then moves those
copies to `.trash/`, the vault-local trash Obsidian also uses. `orphans --trash` moves
unreferenced attachments there too. Files in `.trash/` are not indexed; restore one by moving it
back. A commit (unless `--no-commit`) records the removals, not the trash copies.

## Converting images

Conversion is a separate command you run on purpose; localization never changes bytes.

```bash
vulcan assets convert --to webp --dry-run                 # every PNG, JPEG, GIF, and BMP attachment
vulcan assets convert --to webp --from png,bmp            # only these source formats
vulcan assets convert Attachments/Photos --to jpeg --quality 80
vulcan assets convert --to png --trash-originals
```

`--to` is `png`, `jpeg` (or `jpg`), or `webp`; sources can be PNG, JPEG, GIF, WebP, or BMP
(detected from the bytes), limited by `--from` and by the files or folders named. Images already in
the target format are skipped. The codecs are pure Rust (the `image` crate). PNG and WebP output is
lossless; `--quality` (1 to 100, default 85) applies to JPEG only. The ICC profile and EXIF data are
carried over.

Each converted file is written next to its original with the new extension (`photo.png` becomes
`photo.webp`, or `photo-1.webp` when a different file has that name; a file with the same bytes is
reused), through a synced staging file read back against its hash. Then every link and embed of the
original is pointed at the copy, as a move would rewrite them, in a journaled batch that refuses
notes edited since they were read. Originals stay unless `--trash-originals` moves each one to
`.trash/` after no link to it is left; an original an HTML `<img>` uses always stays, since link
rewrites do not cover HTML.

The report lists, per image and in a dry run too, what the conversion loses:

| Diagnostic | Meaning |
|---|---|
| `alpha_dropped` | JPEG has no transparency; transparent areas are flattened onto white |
| `lossy_reencode` | JPEG output loses detail at the chosen quality |
| `animation_lost` | an animated GIF, APNG, or WebP keeps only its first frame |
| `metadata_stripped` | XMP, PNG text chunks, or JPEG comments are not carried over |
| `bit_depth_reduced` | 16-bit or floating-point samples become 8-bit (JPEG, WebP) |
| `larger_output` | the converted file is bigger than the original |

## Authenticated downloads

Images behind a login can be fetched with a named credential profile in `config.local.toml`:

```toml
[assets.localize.credentials.wiki]
domains = ["wiki.example.com"]
headers = { Authorization = { env = "WIKI_TOKEN" } }
# cookie = { env = "WIKI_COOKIE" }
```

```bash
WIKI_TOKEN="Bearer ..." vulcan assets localize --credentials wiki
```

Credentials are used only when a run names the profile, read from the environment when the run
starts (a dry run never reads them), and sent only to HTTPS hosts on the profile's domains; a
redirect elsewhere continues without them. A shared `config.toml` cannot define profiles. Values
never appear in configuration, notes, the cache, reports, or errors.

### Browser cookies

A profile can take its cookies from a web browser you are signed in with instead of the
environment:

```toml
# .vulcan/config.local.toml
[assets.localize.credentials.portal]
domains = ["portal.example.com"]
browser = { name = "firefox" }                    # the default profile
# browser = { name = "chrome", profile = "Work" } # a profile's name or directory ("Profile 1")
# browser = { name = "brave", path = "/path/to/profile/dir" }
```

```bash
vulcan assets localize --credentials portal --dry-run   # checks the profile, reads no cookie
vulcan assets localize --credentials portal
```

`name` is `firefox`, `chrome`, `chromium`, `brave`, or `edge`. Without `profile` or `path`, Firefox
uses the profile its installation starts with (from `profiles.ini`) and Chromium-family browsers the
last used one, else `Default`. `path` names a profile directory outside the usual folders, such as a
portable, Flatpak, or Snap browser.

Reading a browser's cookies needs the permission profile's `browser_cookies` capability, which is
separate from `network` and allowed only by `unrestricted` among the built-in profiles (see
[permissions](sandbox.md)). The rules on top of those for environment profiles:

- A dry run checks the permission and that the store exists, and reports what it would read; it
  never opens the store, asks a keyring, or sends a request.
- A run copies the cookie database (and its write-ahead log) into a private temporary folder, so a
  running browser's lock does not matter and the browser's files are never changed, then keeps
  only the cookies a host on the profile's `domains` could receive. Containers (Firefox) and
  partitioned cookies (Chromium) are skipped.
- Each request gets the cookies a browser would send to that URL: host-only cookies to their exact
  host, domain cookies to the domain and its subdomains, matching paths, `Secure` cookies over
  HTTPS only, nothing expired. Every redirect hop is checked again, so a redirect off the profile's
  domains continues without cookies.
- When the store holds no usable cookie for the domains, the run fails instead of downloading
  without them; sign in with the browser first. Nothing is ever retried without credentials.
- The report lists how many cookies were used, expired, or could not be decrypted, never their
  names or values. Cookies the server sets are ignored.

How each platform's cookies are decrypted:

| Browser | Linux | macOS | Windows |
|---|---|---|---|
| Firefox | plain store | plain store | plain store |
| Chrome, Chromium, Brave, Edge | `v10`: built-in key; `v11`: password from the Secret Service (`secret-tool`) or KWallet (`kwallet-query`) | password from the login Keychain (`security`) | key in `Local State`, unprotected with DPAPI |

Chrome 127 and later on Windows encrypt cookies with app-bound encryption (`v20`), which only the
browser's own elevated service can undo; Vulcan does not support it, counts such cookies as
unsupported, and fails when none are left. Firefox and other Chromium-family browsers on Windows
are unaffected. Chromium on Windows keeps its cookie database open exclusively while it runs; close
the browser if the run reports `browser_store_locked`. On Linux and macOS the keyring commands must
be installed and the keyring unlocked; macOS may ask once to allow access to the Keychain item.

Test coverage: CI runs on Linux, macOS, and Windows against synthetic stores built by the tests
for every browser family and decryption scheme above, with stand-in `secret-tool`,
`kwallet-query`, and `security` commands, and a real DPAPI round trip on Windows. The keyrings
themselves (a live Secret Service, KWallet, or Keychain) are not exercised in CI.

The feature is compiled in by default (cargo feature `browser-cookies`); a build without it
refuses browser sources with `browser_cookies_unavailable`.

## Settings from Local Images Plus

`vulcan config import local-images-plus` seeds `[assets.localize]` from the Obsidian Local Images
Plus plugin. Its attachment folder and file-name template map to `folder` and `name`
(`${notename}`, `${originalname}`, and `${md5}` become `{note}`, `{source}`, and `{hash:32}`;
the hash is BLAKE3, so new names differ from the plugin's while existing files keep theirs), and
its frontmatter switch, retry count, excluded folders, and URL exclusions map too. The rest is
listed as skipped with a reason: Vulcan never localizes on its own while notes are edited, never
converts images while localizing (`vulcan assets convert` does on request), never adds caption or source lines, and never trashes attachment folders or
orphans as a side effect.
