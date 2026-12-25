#!/usr/bin/env bash
# Run the SilverBullet conformance test (vulcan-cli/tests/silverbullet_conformance.rs)
# against a pinned SilverBullet server release.
#
#   scripts/silverbullet-conformance.sh                    # downloads the pinned release (Linux x86_64)
#   SILVERBULLET=/path/to/silverbullet scripts/silverbullet-conformance.sh
#
# The test sets up a fresh data folder, starts the server on a free loopback
# port, and drives pull, push, and mirror routes (with a reviewed conflict)
# through the `vulcan` binary.
# It needs `curl` and `unzip`. Bump the version and checksum together when a
# new 3.x release is reviewed (vulcan-app/src/silverbullet SUPPORTED_SERIES).
set -euo pipefail

version=3.0.1
asset=silverbullet-server-linux-x86_64.zip
sha256=daf4455383dbb90176c0abc7d70095b15dc88e71cf411cd29f0bcc56a7f08f14

binary=${SILVERBULLET:-}
if [[ -z $binary ]]; then
    if [[ $(uname -s) != Linux || $(uname -m) != x86_64 ]]; then
        echo "no pinned SilverBullet build for $(uname -s) $(uname -m); set SILVERBULLET" >&2
        exit 2
    fi
    cache=${SILVERBULLET_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/vulcan/silverbullet-$version}
    binary=$cache/silverbullet
    if [[ ! -x $binary ]]; then
        mkdir -p "$cache"
        curl -fsSL -o "$cache/$asset" \
            "https://github.com/silverbulletmd/silverbullet/releases/download/$version/$asset"
        echo "$sha256  $cache/$asset" | sha256sum -c -
        unzip -oq "$cache/$asset" -d "$cache"
        chmod +x "$binary"
        rm "$cache/$asset"
    fi
fi

"$binary" --version
VULCAN_SILVERBULLET_CONFORMANCE=$binary \
    cargo test -p vulcan-cli --test silverbullet_conformance -- --nocapture
