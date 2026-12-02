vim9script

# Live sessions: the server holds one per open note bound to a live remote
# document (a HedgeDoc note) and merges others' edits into the buffer.
#
# yegappan/lsp applies `workspace/applyEdit` at the edit's positions even
# when the buffer changed since the server computed it, and its handler
# cannot be replaced. So the plugin initializes with `liveEdits = 'request'`
# and the server sends live edits as `vulcan/liveEdit` requests carrying the
# SHA-256 of the text they were computed for; an edit is applied only while
# the buffer still holds that text, and refused otherwise, so the server
# merges again from the newer text. (A version check would not do: a
# buffer's `b:changedtick`, which yegappan/lsp sends as its version, also
# moves when it is written, which the server never hears about.)

import autoload 'lsp/textedit.vim'
import autoload 'lsp/util.vim' as lsputil
import autoload 'vulcan.vim'
import autoload 'vulcan/cli.vim'

# Each buffer's last reported session: {state, remoteUrl, message}.
export var buffers: dict<dict<any>> = {}

const labels = {
  connecting: 'connecting',
  live: 'live',
  disconnected: 'offline',
  failed: 'failed',
}

# The buffer's text as yegappan/lsp reports it to the server.
def BufferText(bnr: number): string
  var text = bnr->getbufline(1, '$')->join("\n")
  if bnr->getbufvar('&eol')
    text ..= "\n"
  endif
  return text
enddef

# `vulcan/liveEdit`: apply the edit only to the text it was computed for.
export def LiveEdit(lspserver: dict<any>, request: dict<any>)
  var params = request.params
  var change = params.edit.documentChanges[0]
  var bnr = lsputil.LspUriToBufnr(change.textDocument.uri)
  var result: dict<any> = {applied: false}
  if bnr <= 0 || !bnr->bufloaded()
    result.failureReason = 'the buffer is not loaded'
  else
    # Send changes not reported yet first, so the server's next merge
    # starts from them.
    bnr->listener_flush()
    if sha256(BufferText(bnr)) == params.base
      textedit.ApplyTextEdits(bnr, change.edits)
      result.applied = true
    else
      result.failureReason = 'the buffer changed since the edit was computed'
    endif
  endif
  lspserver.sendResponse(request, result, {})
enddef

# `vulcan/liveSession` notifications.
export def OnStatus(params: dict<any>)
  var bnr = lsputil.LspUriToBufnr(params.uri)
  if bnr <= 0
    return
  endif
  if params.state == 'stopped'
    remove(buffers, string(bnr))
  else
    buffers[string(bnr)] = {
      state: params.state,
      remoteUrl: get(params, 'remoteUrl', v:null) ?? '',
      message: get(params, 'message', v:null) ?? '',
    }
  endif
  redrawstatus!
enddef

# A short statusline label for a buffer's session: '⇄ live', '⇄ offline',
# '⇄ failed', or ''. Use as `%{vulcan#live#Status()}`.
export def Status(bnr: number = bufnr()): string
  var state = get(buffers, string(bnr), {})
  var label = get(labels, get(state, 'state', ''), '')
  return label->empty() ? '' : $'⇄ {label}'
enddef

export def Start()
  vulcan.Execute('vulcan.live.start', {uri: vulcan.Uri()})
enddef

export def Stop()
  vulcan.Execute('vulcan.live.stop', {uri: vulcan.Uri()})
enddef

# Publish the saved, unbound note to HedgeDoc and reload it, so its session
# starts.
export def Share(profile: string = '')
  var bnr = bufnr()
  if &modified
    vulcan.Warn('save the note before sharing it')
    return
  endif
  var args = ['hedgedoc', 'create', expand('%:p')]
  if !profile->empty()
    args += ['--profile', profile]
  endif
  cli.JsonOrWarn(args, (values) => {
    var report = get(values, 0, {})
    if bnr->bufexists() && bufnr() == bnr
      edit
    endif
    echomsg $'vulcan: shared as {get(report, "note_url", "a HedgeDoc note")}'
  })
enddef

export def Info()
  var state = get(buffers, string(bufnr()), {})
  if state->empty()
    echomsg 'vulcan: no live session on this buffer'
    return
  endif
  var text = $'live session: {state.state}'
  if !state.remoteUrl->empty()
    text ..= $' — {state.remoteUrl}'
  endif
  if !state.message->empty()
    text ..= $' ({state.message})'
  endif
  echomsg $'vulcan: {text}'
enddef
