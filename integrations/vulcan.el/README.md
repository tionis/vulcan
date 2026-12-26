# vulcan.el

Emacs integration for [Vulcan](../../README.md) vaults: a thin Elisp layer
over the `vulcan lsp` language server, through Emacs's built-in Eglot, and
`vulcan --output json`. Vault semantics (link resolution, tasks, templates,
periodic notes) stay in Vulcan; this package registers the server for notes
inside vaults, adds commands and pickers, and draws query results.

Requires Emacs 29.1 or newer, a Markdown major mode (`markdown-mode` from
the package of that name, or `markdown-ts-mode`), and a `vulcan` binary on
`PATH`. The Neovim and Vim counterparts are
[vulcan.nvim](../vulcan.nvim/README.md) and
[vulcan.vim](../vulcan.vim/README.md).

## Install

Install the copy bundled with your `vulcan` binary:

```sh
vulcan editor emacs install
```

This writes it into `~/.emacs.d/vulcan` (or `~/.config/emacs/vulcan` when
Emacs uses that directory). Then add to your init file:

```elisp
(add-to-list 'load-path "~/.emacs.d/vulcan")
(require 'vulcan)
(vulcan-setup)
```

or, with `use-package`:

```elisp
(use-package vulcan
  :load-path "~/.emacs.d/vulcan"
  :config (vulcan-setup))
```

`vulcan editor emacs status` tells you whether the copy is current,
`self-update` refreshes it, and `M-x vulcan-health` warns when it is stale.
Edited copies are left alone unless you pass `--force`;
`vulcan editor emacs install --dir <path>` installs anywhere else.

`vulcan-setup` puts `vulcan lsp` first in `eglot-server-programs` for
Markdown, but only inside a vault (a folder with `.vulcan/`, `.vulcan.toml`,
or `.obsidian/`): elsewhere the next entry, such as marksman, still
applies. Visiting a note in a vault starts the server (set
`vulcan-auto-start` to nil to start it with `M-x eglot` instead), and the
vault, not the Git repository, is the server's project.

## What you get

From the language server, in any Markdown buffer inside a vault, through
Eglot's commands:

- go to definition on links, embeds, `#heading` and `#^block` subpaths
  (`M-.`), references (`M-?`), hover previews (ElDoc)
- completion after `[[`, `#`, `^`, and in frontmatter
- diagnostics for unresolved and ambiguous links and frontmatter problems
  (Flymake)
- link-safe rename of headings and block ids, and of notes from a link to
  them (`M-x eglot-rename`)
- code actions (`M-x eglot-code-actions`): create a missing note, pick an
  ambiguous link's target, convert link style, complete or reopen a task,
  extract a heading's section into a new note, set a Meta Bind input
- due-date inlay hints (`eglot-inlay-hints-mode`)

From the package, in `vulcan-mode` (on in every note the server manages):

- query results (inline expressions, Dataview, Tasks, Bases) as overlays
  beside their source, refreshed as you pause, on save, and whenever the
  index changes
- the backlink count above the note (Eglot draws no code lenses; click it
  for the backlinks)
- `M-x vulcan-...` commands and pickers (below), under `C-c v`
- buffers that follow notes the server moves
- `M-x vulcan-health`

## Commands

| Command | Key (`C-c v`) | Does |
| --- | --- | --- |
| `vulcan-notes` | `n` | Pick a note |
| `vulcan-search` | `s` | Full-text search |
| `vulcan-tags` | `t` | Pick a tag, then a note with it |
| `vulcan-backlinks` | `b` | References to the current note, in an xref buffer |
| `vulcan-daily`, `vulcan-weekly`, `vulcan-monthly`, `vulcan-periodic` | `d`, `w`, `m` | Open a periodic note, creating it from its template (`C-u` asks for the date) |
| `vulcan-insert-template` | `i` | Insert a template at point |
| `vulcan-toggle-task` | `x` | Complete or reopen the task on the current line |
| `vulcan-capture` | `c` | Append the region, or text you type, to the configured inbox note |
| `vulcan-move` | `M` | Move the current note, rewriting every link |
| `vulcan-extract` | `e` | Extract the section of the heading on this line into a new note, leaving a link (`C-u` visits the new note) |
| `vulcan-scan` | `S` | Rescan the vault (`C-u` rebuilds) |
| `vulcan-render-toggle` | `r` | Toggle query results for this buffer |
| `vulcan-doctor` | `D` | List `vulcan doctor` problems in a buffer `next-error` walks |
| `vulcan-status` | `?` | Show the server's cache and watcher state |
| `vulcan-health` | `h` | Check the setup |
| `vulcan-browse`, `vulcan-bases`, `vulcan-kanban` | | Open Vulcan's TUIs in a terminal buffer |
| `vulcan-live-start`, `vulcan-live-stop` | | Start or stop the buffer's live session |

Pickers use `completing-read`, so Vertico, Ivy, Helm, or the default
completion UI show them.

## Moving notes

Eglot applies a server's edits to buffers but cannot rename files, so
`vulcan-move` saves the note and closes it for the server, lets the server
move it and rewrite the links, and visits it at its new path. When the
server moves a note on disk while a buffer still visits it, the package
re-points that buffer from `vulcan/indexChanged`.

## Live sessions

A note bound to a HedgeDoc note (the HedgeSync `hedgedoc` property, on a
server one of the vault's HedgeDoc profiles serves) syncs live while it is
open: others' edits are merged into the buffer once you pause typing, yours
reach HedgeDoc as you type, and the file changes only when you save. The
mode line shows `Vulcan[live]` while it runs. Eglot refuses an edit for a
buffer version it has moved past, so the server merges such an edit again
from what you typed. Turn automatic sessions off with
`(setq vulcan-initialization-options '(:liveSessions :json-false))` or
`editor.live_sessions = false` in the vault's config.

## Configuration

```elisp
(setq vulcan-binary "vulcan"
      vulcan-root-markers '(".vulcan" ".vulcan.toml" ".obsidian")
      vulcan-major-modes '(markdown-mode gfm-mode markdown-ts-mode)
      vulcan-auto-start t
      ;; :watcher "own"|"client"|"off", :dataviewJs "off"|"static"|"on",
      ;; :liveSessions :json-false (:semanticTokenLegend "standard" is
      ;; added unless set)
      vulcan-initialization-options nil
      vulcan-render-enabled t
      vulcan-render-sources '("inline" "dataview" "dataviewjs" "tasks" "base"
                              "numerals" "metabind" "notice")
      vulcan-render-max-lines 30
      vulcan-render-delay 0.5
      vulcan-backlink-lens t
      vulcan-keymap-prefix "C-c v")   ; set before loading; nil for none
```

Faces: `vulcan-render-face` and `vulcan-lens-face`. `dataviewjs` blocks
render in the strict sandbox, with full evaluation in vaults trusted with
`vulcan trust`. The package asks for the standard semantic-token legend,
since Emacs has no custom token types; Eglot draws semantic tokens from
Emacs 31.

Edits the server sends (from commands, renames, and live sessions) are
applied without Eglot's confirmation prompt, since you asked for them.

## Limitations

- Eglot cannot rename open files; `vulcan-move` works around it, but
  renaming the open note itself through `eglot-rename` on its title is
  refused by the server ("close the note before moving it").
- No workspace-wide diagnostics in Eglot; `vulcan-doctor` covers every note.

## Testing

```sh
VULCAN_BIN=/path/to/vulcan VULCAN_SMOKE_LOG=/tmp/vulcan-el.log \
emacs --batch -Q -l test/smoke.el
```

`cargo test -p vulcan-cli --test emacs_plugin` runs it against the freshly
built binary when Emacs 29 or newer is installed (`VULCAN_REQUIRE_EMACS=1`
makes a missing Emacs a failure).
