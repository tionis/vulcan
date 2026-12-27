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
gives `content_type_mismatch`. Bytes are stored as downloaded; nothing is converted or recompressed.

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

## Settings from Local Images Plus

`vulcan config import local-images-plus` seeds `[assets.localize]` from the Obsidian Local Images
Plus plugin. Its attachment folder and file-name template map to `folder` and `name`
(`${notename}`, `${originalname}`, and `${md5}` become `{note}`, `{source}`, and `{hash:32}`;
the hash is BLAKE3, so new names differ from the plugin's while existing files keep theirs), and
its frontmatter switch, retry count, excluded folders, and URL exclusions map too. The rest is
listed as skipped with a reason: Vulcan never localizes on its own while notes are edited, never
converts images, never adds caption or source lines, and never trashes attachment folders or
orphans as a side effect.
