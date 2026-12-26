#!/usr/bin/env bash
# Run a test command with HOME and the XDG base directories pointed at an
# empty temporary directory, and fail if anything appears there afterwards.
# Tests must keep their state in their own temporary directories; a write
# here would land in the real user's ~/.config/vulcan, ~/.local/state/vulcan
# and so on when the suites run on a developer machine.
#
#   scripts/test-home-guard.sh                            # cargo test --workspace
#   scripts/test-home-guard.sh cargo test -p vulcan-cli   # any command
#
# The Rust toolchain is resolved before HOME changes, so rustup and mise
# installations keep working. XDG_RUNTIME_DIR stays: it holds sockets, not
# state, and a long temporary path would exceed the socket path limit.
set -euo pipefail

if [ $# -eq 0 ]; then
    set -- cargo test --workspace
fi

export CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
export RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
if [ "$1" = cargo ]; then
    cargo=$(rustup which cargo 2>/dev/null || command -v cargo)
    PATH="$(dirname "$cargo"):$PATH"
    shift
    set -- "$cargo" "$@"
fi

# mise keeps its trust decisions and installs under the XDG directories, and
# trusts the global configuration only under the real HOME; without these its
# shims (python3, node) refuse to run.
if command -v mise >/dev/null 2>&1; then
    export MISE_CONFIG_DIR=${MISE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/mise}
    export MISE_DATA_DIR=${MISE_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/mise}
    export MISE_STATE_DIR=${MISE_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/mise}
    export MISE_CACHE_DIR=${MISE_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/mise}
    export MISE_TRUSTED_CONFIG_PATHS=${MISE_TRUSTED_CONFIG_PATHS:-$MISE_CONFIG_DIR}
fi

home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
export HOME=$home/home
export XDG_CONFIG_HOME=$home/config
export XDG_DATA_HOME=$home/data
export XDG_STATE_HOME=$home/state
export XDG_CACHE_HOME=$home/cache
mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" \
    "$XDG_CACHE_HOME"

status=0
"$@" || status=$?

leaked=$(cd "$home" && find . -mindepth 2 | sort | sed 's|^\./|  |')
if [ -n "$leaked" ]; then
    echo "test-home-guard: the tests wrote outside their temporary directories:" >&2
    echo "$leaked" >&2
    [ "$status" -ne 0 ] || status=1
fi
exit "$status"
