# QuickAdd fixture vault

Settings as QuickAdd 2.37.1 (chhoumann/quickadd `c6d82713`) persists them in
`.obsidian/plugins/quickadd/data.json`, written by hand for Vulcan's tests (no upstream files are
vendored). It uses the legacy single `templateFolderPath` key and holds one choice of each kind:
capture and template choices Vulcan runs headlessly, choices that need an editor (the active file,
a folder picker), Macro and Multi choices, an unknown choice type, and an AI provider with a stored
API key. `docs/design/obsidian-plugins.md` describes the boundary this fixture pins.
