# Editing a vault in Neovim, Vim, Emacs, and other editors

Vulcan ships a language server, `vulcan lsp`, so any editor with an LSP client
gets vault-aware editing: go to definition on links, backlinks, hover
previews, completion of links, headings, block ids, tags, frontmatter keys, and the
frontmatter values an mdbase type's schema allows (`enum`, `const`, `oneOf`),
diagnostics for broken links, link-safe renames, and code actions. Start it
from the editor; it speaks JSON-RPC on stdin/stdout.

The server finds the vault from the editor's workspace folder (or
`--root <dir>`), and never initializes one: run `vulcan index init` in the
vault first. The editor contract, including the custom `vulcan/` methods, is in
[the editor integration spec](../specs/editor-integration.md).

## Neovim

The recommended setup is the bundled plugin,
[`integrations/vulcan.nvim`](../../integrations/vulcan.nvim/README.md). It
registers the server and adds pickers, `:Vulcan` commands (daily notes,
templates, task toggling, moves, doctor), query results as virtual text, and
`:checkhealth vulcan`.

```sh
vulcan editor nvim install   # into Neovim's package directory; re-run after updates
```

Then call `require('vulcan').setup()`, or with lazy.nvim (which does not load
the package directory) point a spec at the installed copy:

```lua
{ dir = vim.fn.stdpath('data') .. '/site/pack/vulcan/start/vulcan.nvim', ft = 'markdown', cmd = 'Vulcan', opts = {} }
```

On AstroNvim, add `dependencies = { 'AstroNvim/astrolsp' }` to that spec so
AstroLSP's keymaps attach to the client the plugin starts, and do not list
`vulcan` in AstroLSP's `servers`; the plugin README has the full spec.

Without the plugin, Neovim 0.11+ needs only:

```lua
vim.lsp.config('vulcan', {
  cmd = { 'vulcan', 'lsp' },
  filetypes = { 'markdown' },
  root_markers = { '.vulcan', '.vulcan.toml', '.obsidian' },
})
vim.lsp.enable('vulcan')
```

For live Markdown rendering add render-markdown.nvim or markview.nvim, and
image.nvim or snacks.image for images; Vulcan does not draw Markdown itself.

## Vim

The recommended setup is the bundled plugin,
[`integrations/vulcan.vim`](../../integrations/vulcan.vim/README.md), on top
of [yegappan/lsp](https://github.com/yegappan/lsp) (Vim 9). It registers the
server itself and adds pickers, `:Vulcan` commands, query results as virtual
text, buffers that follow moved notes, and `:Vulcan health`.

```sh
vulcan editor vim install   # into ~/.vim/pack/vulcan/start; re-run after updates
```

One Vim session serves one vault, since yegappan/lsp starts one server per
registration.

Without the plugin, with yegappan/lsp:

```vim
call LspAddServer([#{
      \ name: 'vulcan',
      \ filetype: ['markdown'],
      \ path: 'vulcan',
      \ args: ['lsp'],
      \ rootSearch: ['.vulcan/', '.vulcan.toml', '.obsidian/'],
      \ runIfSearch: ['.vulcan/', '.vulcan.toml', '.obsidian/'],
      \ }])
```

(yegappan/lsp wants a trailing `/` on directory markers.) Without the plugin,
moving an open note leaves its buffer on the old path; reopen it from its new
one.

With [vim-lsp](https://github.com/prabirshrestha/vim-lsp):

```vim
autocmd User lsp_setup call lsp#register_server({
      \ 'name': 'vulcan',
      \ 'cmd': {server_info -> ['vulcan', 'lsp']},
      \ 'allowlist': ['markdown'],
      \ 'root_uri': {server_info -> lsp#utils#path_to_uri(
      \     lsp#utils#find_nearest_parent_directory(lsp#utils#get_buffer_path(), '.vulcan/'))},
      \ })
```

Pickers work through the CLI, for example with fzf.vim (paths are vault-relative, so run Vim from the vault root):

```vim
command! VulcanNotes call fzf#run(fzf#wrap({'source': 'vulcan ls --format paths', 'sink': 'edit'}))
" Creates today's daily note from its template when missing, then opens it.
command! VulcanDaily execute 'edit' trim(system('vulcan --output json periodic daily --no-edit 2>/dev/null | jq -r .path'))
```

## Helix

Helix has no plugins, so its integration,
[`integrations/helix`](../../integrations/helix/README.md), is configuration
the binary merges into `~/.config/helix/`, keeping your own settings:

```sh
vulcan editor helix install --dry-run   # preview as a diff, then without --dry-run
```

Its `languages.toml` registers the server for Markdown and starts it only in
vaults; its `config.toml` adds keybindings under `space v` for daily notes,
task toggling, section extraction, capture, and rescans, through
`:lsp-workspace-command`. Start Helix in the vault. Query results are not
drawn, since Helix has no virtual text for servers.

## Emacs

The Emacs package is
[`integrations/vulcan.el`](../../integrations/vulcan.el/README.md), a thin
layer over the built-in Eglot (Emacs 29+). Install the copy that matches your
binary, then load it from your init file:

```sh
vulcan editor emacs install   # into ~/.emacs.d/vulcan; re-run after updates
```

```elisp
(add-to-list 'load-path "~/.emacs.d/vulcan")
(require 'vulcan)
(vulcan-setup)
```

`vulcan-setup` registers the server for Markdown only inside vaults (another
Markdown server keeps working elsewhere) and starts it when you visit a
note. The package adds `M-x vulcan-...` commands under `C-c v` (pickers for
notes, search, and tags, backlinks, periodic notes, templates, task
toggling, capture, moves, section extraction, scans, doctor, and the TUIs),
draws query results and the backlink count as overlays, and keeps buffers on
notes the server moves. Eglot cannot rename open files, so moving the open
note goes through `vulcan-move`. `M-x vulcan-health` checks the setup.

Without the package, Eglot needs only:

```elisp
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs '(markdown-mode . ("vulcan" "lsp"))))
```

## Several vaults in one workspace

Editors that open several workspace folders in one session (VS Code
multi-root workspaces, Helix, Zed) can mix vaults: the server serves each
folder's vault separately, so links, diagnostics, and renames stay inside
the vault a note belongs to, while workspace symbols and diagnostics cover
all of them. Neovim starts one server per vault root instead.

## Several editors on one vault

Each editor process runs its own server. One Vulcan process per vault holds
`.vulcan/index-owner.lock` and indexes file system changes; it may be an editor,
the daemon, or `vulcan serve`. The others follow it, receive its changes, and
take over when it exits. Set `initializationOptions.watcher` to `"client"` to rely on the
editor's file watching instead, or `"off"` to index only saved files.

## Live HedgeDoc notes

A note bound to a HedgeDoc note (the HedgeSync `hedgedoc` property, on a
server one of the vault's HedgeDoc profiles serves) syncs live while it is
open: others' edits are merged into the buffer once you pause typing for a
moment, your edits reach HedgeDoc as you type, and the file changes only when
you save. Closing the buffer sends your last edits. Saving records the text
as what the note's routes compare against, so closing without saving is safe.
The server reports each session with a `vulcan/liveSession` notification.

- **Neovim:** `:Vulcan live` shows the session, `:Vulcan live stop` and
  `:Vulcan live start` stop and restart it, and `:Vulcan live share` publishes
  an unbound note and starts one. Add `require('vulcan.live').status()` to
  your statusline.
- **Helix:** works with the `vulcan editor helix install` configuration, which
  declares that Helix refuses edits for an outdated document.
- **Vim:** with vulcan.vim, `:Vulcan live` and its `start`, `stop`, and
  `share` actions work as in Neovim, and `%{vulcan#live#Status()}` shows the
  session in the statusline. vulcan.vim checks each edit against the buffer
  before applying it; without the plugin, yegappan/lsp can put a remote edit
  in the wrong place if it crosses your typing.
- **Emacs:** with vulcan.el, `vulcan-live-start` and `vulcan-live-stop`
  control the session, and the mode line shows `Vulcan[live]`. Eglot refuses
  an edit for a buffer version it has moved past, so a remote edit that
  crosses your typing is merged again.
- **Other clients:** sessions start the same way. Run `vulcan.live.start` or
  `vulcan.live.stop` with `[{"uri": "<file URI>"}]` as workspace commands to
  control them by hand.

Set `editor.live_sessions = false` in `.vulcan/config.toml`, or the
`liveSessions = false` initialization option, to keep notes from going live
when they open.

## Safety

- Unsaved buffer text never reaches the cache; other Vulcan commands see a
  note's changes once it is saved.
- Renames and moves write closed files as one journaled batch and edit open
  buffers, including unsaved text, through the editor.
- `dataviewjs` blocks run in the strict sandbox (computation and index reads;
  no file access, network, or writes) in every vault. Vaults you trust with
  `vulcan trust` get full evaluation, which still never writes.
- `vulcan --permissions <profile> lsp` hides notes the profile cannot read and
  checks every planned change against the profile.
