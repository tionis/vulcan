# vulcan.nvim

Neovim integration for [Vulcan](../../README.md) vaults: a thin layer over the
`vulcan lsp` language server and `vulcan --output json`. Vault semantics (link
resolution, tasks, templates, periodic notes) stay in Vulcan; this plugin
registers the server, adds commands and pickers, and draws query results.

Requires Neovim 0.10 or newer (0.11+ recommended) and a `vulcan` binary on
`PATH`.

## Install

The `vulcan` binary carries this plugin, so the installed copy always matches
the server it talks to:

```sh
vulcan editor nvim install
```

This writes it into Neovim's package directory
(`stdpath('data')/site/pack/vulcan/start/vulcan.nvim`), where Neovim loads it
without a plugin manager; then call `require('vulcan').setup()` from your
config. `vulcan editor nvim status` tells you whether the copy is current,
`self-update` refreshes it, and `:checkhealth vulcan` warns when it is stale.
Edited copies are left alone unless you pass `--force`.

With lazy.nvim, which does not load Neovim's package directory, point a spec
at the installed copy (`vulcan editor nvim path` prints it) or at a checkout:

```lua
{
  dir = vim.fn.stdpath('data') .. '/site/pack/vulcan/start/vulcan.nvim',
  -- or: dir = '/path/to/vulcan/integrations/vulcan.nvim',
  ft = 'markdown',
  cmd = 'Vulcan',
  opts = {},
}
```

`vulcan editor nvim install --dir <path>` installs anywhere else.

Distributions that set up LSP keymaps from their own `LspAttach` handler
(AstroNvim's AstroLSP, for example) must load before this plugin starts the
client, or `gd` and the distribution's other LSP mappings never attach. List
the distribution's LSP plugin as a dependency; for AstroNvim:

```lua
{
  dir = vim.fn.stdpath('data') .. '/site/pack/vulcan/start/vulcan.nvim',
  name = 'vulcan.nvim',
  dependencies = { 'AstroNvim/astrolsp' },
  ft = 'markdown',
  cmd = 'Vulcan',
  opts = {},
}
```

Do not also list `vulcan` in AstroLSP's `servers`: the plugin registers and
enables the server itself.

## What you get

From the language server, in any Markdown buffer inside a vault (a folder with
`.vulcan/`, `.vulcan.toml`, or `.obsidian/`):

- go to definition on links, embeds, `#heading` and `#^block` subpaths
- references (backlinks), hover previews, document and workspace symbols
- completion after `[[`, `#`, `^`, and in frontmatter
- diagnostics for unresolved and ambiguous links and frontmatter problems
- link-safe rename of notes, headings, and block ids (`vim.lsp.buf.rename()`)
- code actions: create a missing note, pick an ambiguous link's target,
  convert link style, complete or reopen a task, extract a heading's section
  into a new note
- semantic highlighting of links, tags, inline fields, and block ids, with
  unresolved links dimmed (override the `@lsp.type.*.markdown` and
  `@lsp.mod.unresolved.markdown` highlight groups to restyle them)
- a backlink count above each note and due-date hints on open tasks

From the plugin:

- query results (inline expressions, Dataview, Tasks, Bases) as virtual text
  beside their source, refreshed on save and whenever the index changes
- `:Vulcan` commands and pickers (below)
- `:checkhealth vulcan`

## Commands

| Command | Does |
| --- | --- |
| `:Vulcan notes` | Pick a note |
| `:Vulcan search [query]` | Full-text search |
| `:Vulcan tags` | Pick a tag, then a note with it |
| `:Vulcan backlinks` | References to the current note |
| `:Vulcan daily [date]`, `weekly`, `monthly`, `periodic {type} [date]` | Open a periodic note, creating it from its template |
| `:Vulcan template [name]` | Insert a template at the cursor |
| `:Vulcan task` | Complete or reopen the task on the cursor line |
| `:Vulcan extract[!]` | Extract the section of the heading on the cursor line into a new note, leaving a link (`!` opens the new note) |
| `:Vulcan capture [text]` | Append a quick capture to the configured inbox note |
| `:Vulcan move [path]` | Move the current note, rewriting every link |
| `:Vulcan scan[!]` | Rescan the vault (`!` rebuilds) |
| `:Vulcan render` | Toggle query results for this buffer |
| `:Vulcan doctor` | Load `vulcan doctor` problems into the quickfix list |
| `:Vulcan problems` | Show problems in every note as diagnostics, kept current as the index changes (Neovim 0.12+; falls back to `doctor`) |
| `:Vulcan status` | Show the server's cache and watcher state |
| `:Vulcan browse`, `bases [file]`, `kanban [file]` | Open Vulcan's TUIs in a floating terminal |
| `:Vulcan live [info]`, `live start`, `live stop` | Show, start, or stop the buffer's live session |
| `:Vulcan live share [profile]` | Publish the (saved, unbound) note to HedgeDoc with `vulcan hedgedoc create`, then reopen it so its live session starts |

Pickers use `vim.ui.select`, so they appear in telescope, fzf-lua, snacks, or
whatever `ui.select` provider you have configured (for example fzf-lua's
`register_ui_select()` or snacks' `picker.ui_select`).

## Live sessions

A note bound to a HedgeDoc note (the HedgeSync `hedgedoc` property, on a
server one of the vault's HedgeDoc profiles serves) syncs live while it is
open: others' edits are merged into the buffer, yours are sent as you type,
and the file changes only when you save. Routes leave the note alone
meanwhile, and closing the buffer sends your last edits. Put the session in
your statusline with `require('vulcan.live').status()`, which returns
`⇄ live`, `⇄ offline` (reconnecting), `⇄ failed`, or an empty string:

```lua
vim.o.statusline = "%f %m %{v:lua.require'vulcan.live'.status()}"
```

The plugin refuses edits the server computed for an older buffer version
(Neovim's own handler skips them but reports them applied), so the server
computes them again from what you typed. Turn automatic sessions off with
`init_options = { liveSessions = false }` or `editor.live_sessions = false`
in the vault's config, and use `:Vulcan live start` per note.

## Configuration

```lua
require('vulcan').setup({
  binary = 'vulcan',           -- executable for CLI calls
  cmd = nil,                   -- server command; defaults to { binary, 'lsp' }
  root_markers = { '.vulcan', '.vulcan.toml', '.obsidian' },
  init_options = {             -- sent to the server
    -- watcher = 'own',        -- 'own' | 'client' | 'off'
    -- dataviewJs = nil,       -- 'off' | 'static' | 'on'; unset follows `vulcan trust`
    -- liveSessions = nil,     -- false: no automatic live sessions
  },
  codelens = true,             -- backlink-count lens on each note
  inlay_hints = true,          -- due-date hints on open tasks
  render = {
    enabled = true,
    sources = { 'inline', 'dataview', 'dataviewjs', 'tasks', 'base', 'notice' },
    max_lines = 30,
  },
  keymaps = {                  -- buffer-local in vault notes; false disables one
    notes = '<leader>vn', search = '<leader>vs', tags = '<leader>vt',
    daily = '<leader>vd', template = '<leader>vi',
    toggle_task = '<leader>vx', render = '<leader>vr',
  },
})
```

`dataviewjs` blocks always render in the strict sandbox (computation and index
reads; no file access, network, or writes). Vaults you trust with
`vulcan trust` get full evaluation, which still never writes. Set
`dataviewJs = 'off'` to turn them off, or `'static'` to keep even trusted
vaults sandboxed.

Recommended companions: render-markdown.nvim or markview.nvim for live
Markdown rendering, and image.nvim or snacks.image for images.

## Testing

```sh
nvim --headless -u NONE -l test/smoke.lua /path/to/vulcan
```

`test/live.lua` exercises live sessions; it needs a HedgeDoc server URL as a
second argument with a note `plan` holding `remote`. `cargo test -p vulcan-cli
--test nvim_plugin` runs both against the freshly built binary (and an
in-process HedgeDoc test server) when Neovim 0.10+ is installed.
