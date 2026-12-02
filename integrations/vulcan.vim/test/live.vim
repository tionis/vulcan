vim9script
# Headless test of live sessions in Vim against a real `vulcan` binary,
# yegappan/lsp, and a HedgeDoc test server (started by
# `vulcan-cli/tests/vim_plugin.rs`):
#
#   VULCAN_BIN=/path/to/vulcan VULCAN_VIM_LSP=/path/to/yegappan/lsp \
#   VULCAN_HEDGEDOC=<server url> VULCAN_SMOKE_LOG=/tmp/log \
#   vim -Nu NONE -i NONE -es -S test/live.vim
#
# The server holds a note `plan` with the text `remote`. The script opens a
# note bound to it, waits for that text in the buffer, checks that edits
# for another text are refused and that saving does not stop later edits,
# types a line, and stops the session; the Rust side then checks HedgeDoc
# got the line.

const BINARY = $VULCAN_BIN
const LOG = $VULCAN_SMOKE_LOG
const PLUGIN_ROOT = expand('<sfile>:p:h:h')

var failures = 0

def Log(line: string)
  writefile([line], LOG, 'a')
enddef

def Check(condition: bool, message: string)
  if condition
    Log($'ok   {message}')
  else
    failures += 1
    Log($'FAIL {message}')
  endif
enddef

def Wait(Condition: func, timeout: number = 15000): bool
  var waited = 0
  while waited < timeout
    if Condition()
      return true
    endif
    # Headless Vim never redraws, which is when yegappan/lsp's change
    # listeners would report edits; flush them as a redraw would.
    for info in getbufinfo({bufloaded: true})
      listener_flush(info.bufnr)
    endfor
    sleep 50m
    waited += 50
  endwhile
  return Condition()
enddef

var vault = tempname()
const FRONT = ['---', 'hedgedoc: plan', '---']

def Text(): string
  return getline(1, '$')->join("\n") .. "\n"
enddef

# Hand `vulcan/liveEdit` an insertion at the start of the body computed for
# the text hashing to `base`; returns the response.
def LiveEdit(base: string): dict<any>
  var response: dict<any> = {}
  var server = {sendResponse: (_, result, _) => {
    response = result
  }}
  vulcan#live#LiveEdit(server, {params: {
    base: base,
    edit: {documentChanges: [{
      textDocument: {uri: vulcan#Uri(), version: 1},
      edits: [{range: {start: {line: 3, character: 0}, end: {line: 3, character: 0}}, newText: 'x'}],
    }]},
  }})
  return response
enddef

def Main()
  mkdir($'{vault}/.vulcan', 'p')
  writefile([
    '[integrations.hedgedoc.profiles.pad]',
    $'server_url = "{$VULCAN_HEDGEDOC}"',
    'cookie_store = false',
  ], $'{vault}/.vulcan/config.toml')
  var plan = $'{vault}/Plan.md'
  writefile(FRONT, plan)
  var output = system($'{shellescape(BINARY)} --root {shellescape(vault)} index init --no-import')
  if v:shell_error != 0
    throw output
  endif

  execute $'edit {fnameescape(plan)}'
  Check(Wait(() => !vulcan#Server()->empty() && vulcan#Server().ready), 'language server attaches')
  Check(get(vulcan#Server().initializationOptions, 'liveEdits', '') == 'request', 'the plugin asks for checked live edits')
  Check(Wait(() => getline(4) == 'remote'), "HedgeDoc's text arrives in the buffer")
  Check(Wait(() => vulcan#live#Status() == '⇄ live'), 'the statusline shows the session')
  Check(readfile(plan) == FRONT, 'the file is not written')
  Check(&modified, 'the buffer is left for the user to save')

  # An edit computed for other text is refused and changes nothing.
  var before = Text()
  var refused = LiveEdit(sha256('other text'))
  Check(refused == {applied: false, failureReason: 'the buffer changed since the edit was computed'}, $'an edit for other text is refused: {refused}')
  Check(Text() == before, 'the refused edit changed nothing')

  # Writing moves b:changedtick without a text change; edits still apply.
  silent write
  var applied = LiveEdit(sha256(Text()))
  Check(applied == {applied: true}, $'an edit for the current text applies after a save: {applied}')
  Check(getline(4) == 'xremote', 'the applied edit is in the buffer')
  setline(4, 'remote')

  append('$', 'typed')
  silent write
  # Let the edit reach HedgeDoc, then stop.
  Wait(() => false, 1500)
  Vulcan live stop
  Check(Wait(() => vulcan#live#Status() == ''), 'the session stops')
  Check(getline(1, '$') == FRONT + ['remote', 'typed'], 'the buffer keeps its text')
enddef

def Finish()
  try
    Main()
  catch
    failures += 1
    Log($'FAIL {v:exception} at {v:throwpoint}')
  endtry
  delete(vault, 'rf')
  if failures > 0
    Log('messages: ' .. execute('messages'))
    Log($'{failures} check(s) failed')
    cquit 1
  endif
  Log('all checks passed')
  qall!
enddef

execute $'set runtimepath^={fnameescape($VULCAN_VIM_LSP)}'
execute $'set runtimepath^={fnameescape(PLUGIN_ROOT)}'
filetype on
runtime plugin/lsp.vim
runtime plugin/vulcan.vim
g:vulcan = {binary: BINARY}
autocmd VimEnter * ++once ++nested Finish()
