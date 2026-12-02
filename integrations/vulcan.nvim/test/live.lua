-- Headless test of live sessions in Neovim against a real `vulcan` binary
-- and a HedgeDoc test server (started by `vulcan-cli/tests/nvim_plugin.rs`):
--
--   nvim --headless -u NONE -l test/live.lua /path/to/vulcan <server url>
--
-- The server holds a note `plan` with the text `remote`. The script opens a
-- note bound to it, waits for that text in the buffer, types a line, and
-- stops the session; the Rust side then checks HedgeDoc got the line.

local binary = assert(_G.arg[1], 'usage: live.lua <vulcan binary> <server url>')
local server = assert(_G.arg[2], 'usage: live.lua <vulcan binary> <server url>')
local plugin_root = vim.fs.dirname(vim.fs.dirname(debug.getinfo(1, 'S').source:sub(2)))
vim.opt.runtimepath:prepend(plugin_root)
vim.cmd.runtime('plugin/vulcan.lua')
vim.cmd('filetype on')

local failures = 0
local function check(condition, message)
  if condition then
    print('ok   ' .. message)
  else
    failures = failures + 1
    print('FAIL ' .. message)
  end
end

local function wait(condition, timeout)
  return vim.wait(timeout or 15000, condition, 50)
end

local vault = vim.fn.tempname()
vim.fn.mkdir(vim.fs.joinpath(vault, '.vulcan'), 'p')
vim.fn.writefile({
  '[integrations.hedgedoc.profiles.pad]',
  ('server_url = "%s"'):format(server),
  'cookie_store = false',
}, vim.fs.joinpath(vault, '.vulcan', 'config.toml'))
local front = { '---', 'hedgedoc: plan', '---' }
local plan = vim.fs.joinpath(vault, 'Plan.md')
vim.fn.writefile(front, plan)
local result = vim.system({ binary, '--root', vault, 'index', 'init', '--no-import' }, { text = true }):wait()
assert(result.code == 0, result.stderr)

local vulcan = require('vulcan')
local live = require('vulcan.live')
vulcan.setup({ binary = binary, keymaps = {} })
vim.cmd.edit(plan)
local bufnr = vim.api.nvim_get_current_buf()
check(wait(function() return vulcan.client() ~= nil end), 'language server attaches')
check(vulcan.client().config.init_options.liveEdits == 'checked', 'the plugin promises to refuse stale edits')

local function lines()
  return vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
end
check(wait(function() return lines()[4] == 'remote' end), "HedgeDoc's text arrives in the buffer")
check(wait(function() return live.status(bufnr) == '⇄ live' end), 'the statusline shows the session')
check(table.concat(vim.fn.readfile(plan), '\n') == table.concat(front, '\n'), 'the file is not written')
check(vim.bo[bufnr].modified, 'the buffer is left for the user to save')

-- A stale edit is refused rather than reported as applied.
local stale = live.apply_edit(nil, {
  edit = { documentChanges = { {
    textDocument = { uri = vim.uri_from_bufnr(bufnr), version = 1 },
    edits = { { range = { start = { line = 0, character = 0 }, ['end'] = { line = 0, character = 0 } }, newText = 'x' } },
  } } },
}, { client_id = vulcan.client().id, bufnr = bufnr })
check(stale and stale.applied == false, 'an edit for an older buffer version is refused')
check(lines()[1] == '---', 'the refused edit changed nothing')

vim.api.nvim_buf_set_lines(bufnr, -1, -1, false, { 'typed' })
vim.cmd('silent write')
-- Let the edit reach HedgeDoc, then stop.
vim.wait(1000)
vim.cmd('Vulcan live stop')
check(wait(function() return live.status(bufnr) == '' end), 'the session stops')
check(table.concat(lines(), '\n') == table.concat(vim.list_extend(vim.deepcopy(front), { 'remote', 'typed' }), '\n'), 'the buffer keeps its text')

for _, client in ipairs(vim.lsp.get_clients({ name = 'vulcan' })) do
  client:stop()
end
vim.fn.delete(vault, 'rf')
if failures > 0 then
  print(('%d check(s) failed'):format(failures))
  vim.cmd('cquit 1')
end
print('all checks passed')
