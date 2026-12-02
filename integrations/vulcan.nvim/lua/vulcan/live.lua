-- Live sessions: the server holds one per open note bound to a live remote
-- document (a HedgeDoc note) and merges others' edits into the buffer.
-- This module keeps each buffer's session state for the statusline, makes
-- Neovim refuse edits for a buffer version it has moved past (so the
-- server sends them again instead of losing them), and wires the commands.

local M = {}

--- @class vulcan.LiveState
--- @field state string `connecting`, `live`, `disconnected`, `stopped`, or `failed`
--- @field remoteUrl string?
--- @field message string?

--- Each buffer's last reported session state.
--- @type table<integer, vulcan.LiveState>
M.buffers = {}

local labels = {
  connecting = 'connecting',
  live = 'live',
  disconnected = 'offline',
  failed = 'failed',
}

--- A short statusline label for a buffer's session: `⇄ live`, `⇄ offline`,
--- or an empty string without one.
--- @param bufnr? integer
--- @return string
function M.status(bufnr)
  local state = M.buffers[bufnr == nil and vim.api.nvim_get_current_buf() or bufnr]
  local label = state and labels[state.state]
  return label and ('⇄ ' .. label) or ''
end

--- `vulcan/liveSession` notifications.
function M.on_status(_, result)
  local bufnr = vim.uri_to_bufnr(result.uri)
  if result.state == 'stopped' then
    M.buffers[bufnr] = nil
  else
    M.buffers[bufnr] = {
      state = result.state,
      remoteUrl = result.remoteUrl ~= vim.NIL and result.remoteUrl or nil,
      message = result.message ~= vim.NIL and result.message or nil,
    }
  end
  vim.cmd.redrawstatus({ bang = true })
end

local function buffer_version(bufnr)
  local versions = vim.lsp.util.buf_versions
  return versions and versions[bufnr] or vim.b[bufnr].changedtick
end

--- `workspace/applyEdit`, refusing an edit for an older buffer version.
--- Neovim's own handler skips such an edit but reports it applied.
function M.apply_edit(err, result, ctx)
  for _, change in ipairs(result and result.edit and result.edit.documentChanges or {}) do
    local document = change.textDocument
    if document and document.version and document.version ~= vim.NIL and document.version > 0 then
      local bufnr = vim.uri_to_bufnr(document.uri)
      if vim.api.nvim_buf_is_loaded(bufnr) and buffer_version(bufnr) ~= document.version then
        return { applied = false, failureReason = 'the buffer changed since the edit was computed' }
      end
    end
  end
  return vim.lsp.handlers['workspace/applyEdit'](err, result, ctx)
end

--- Start the current buffer's session (for a note opened while automatic
--- sessions are off, or after one stopped).
function M.start()
  require('vulcan').execute('vulcan.live.start', { uri = vim.uri_from_bufnr(0) })
end

--- Stop the current buffer's session; the buffer keeps its text.
function M.stop()
  require('vulcan').execute('vulcan.live.stop', { uri = vim.uri_from_bufnr(0) })
end

--- Publish the current (unbound) note to HedgeDoc and bind it, then reload
--- it so the server starts its session.
--- @param profile? string HedgeDoc profile, when several are configured
function M.share(profile)
  local bufnr = vim.api.nvim_get_current_buf()
  if vim.bo[bufnr].modified then
    vim.notify('vulcan: save the note before sharing it', vim.log.levels.WARN)
    return
  end
  local args = { 'hedgedoc', 'create', vim.api.nvim_buf_get_name(bufnr) }
  if profile then
    vim.list_extend(args, { '--profile', profile })
  end
  require('vulcan.cli').json_or_notify(args, function(values)
    local report = values[1] or {}
    if vim.api.nvim_buf_is_valid(bufnr) then
      vim.api.nvim_buf_call(bufnr, function()
        vim.cmd.edit()
      end)
    end
    vim.notify(('vulcan: shared as %s'):format(report.note_url or 'a HedgeDoc note'))
  end)
end

--- Describe the current buffer's session.
function M.info()
  local state = M.buffers[vim.api.nvim_get_current_buf()]
  if not state then
    vim.notify('vulcan: no live session on this buffer')
    return
  end
  local text = ('live session: %s'):format(state.state)
  if state.remoteUrl then
    text = text .. ' — ' .. state.remoteUrl
  end
  if state.message then
    text = text .. ' (' .. state.message .. ')'
  end
  vim.notify('vulcan: ' .. text)
end

return M
