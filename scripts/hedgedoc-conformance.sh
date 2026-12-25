#!/usr/bin/env bash
# Run the HedgeDoc conformance test (vulcan-cli/tests/hedgedoc_conformance.rs)
# against a pinned HedgeDoc 1 release with SQLite.
#
#   scripts/hedgedoc-conformance.sh            # the newest pinned release
#   HEDGEDOC_VERSION=1.10.4 scripts/hedgedoc-conformance.sh
#
# Needs Node.js 20.17 or later with corepack (for Yarn), curl, and tar. To test
# another server, skip this script and run the test with
# VULCAN_HEDGEDOC_CONFORMANCE set to a HedgeDoc URL that lets guests create and
# edit notes:
#   cargo test -p vulcan-cli --test hedgedoc_conformance
set -euo pipefail

version=${HEDGEDOC_VERSION:-1.12.3}
case $version in
    # The oldest release Vulcan supports, and the newest reviewed one.
    1.10.4) sha256=908bbbc828e9fd529509c61670cfc7c57f7807ed5bb7139026d3e5571f366b92 ;;
    1.12.3) sha256=58b91922938b52042ce1bdfec83121e02e577b141638f40f8eae8a081f38049b ;;
    *)
        echo "HedgeDoc $version is not pinned here; add its checksum" >&2
        exit 2
        ;;
esac
port=${VULCAN_TEST_HEDGEDOC_PORT:-3300}
work=$(mktemp -d)
trap 'kill "${server:-0}" 2>/dev/null || true; rm -rf "$work"' EXIT

archive=hedgedoc-$version.tar.gz
curl -fsSL -o "$work/$archive" \
    "https://github.com/hedgedoc/hedgedoc/releases/download/$version/$archive"
echo "$sha256  $work/$archive" | sha256sum -c -
tar xzf "$work/$archive" -C "$work"
mkdir -p "$work/bin"
corepack enable --install-directory "$work/bin"
export PATH=$work/bin:$PATH
(cd "$work/hedgedoc" && COREPACK_ENABLE_DOWNLOAD_PROMPT=0 yarn workspaces focus --production)

(
    cd "$work/hedgedoc"
    export NODE_ENV=production \
        CMD_DB_URL="sqlite://$work/db.sqlite" \
        CMD_DOMAIN=127.0.0.1 CMD_PORT="$port" CMD_URL_ADDPORT=true CMD_PROTOCOL_USESSL=false \
        CMD_ALLOW_ANONYMOUS=true CMD_ALLOW_ANONYMOUS_EDITS=true CMD_DEFAULT_PERMISSION=freely \
        CMD_SESSION_SECRET=conformance-secret CMD_LOGLEVEL=warn
    exec node app.js
) >"$work/hedgedoc.log" 2>&1 &
server=$!
for _ in $(seq 1 150); do
    if curl -fs -o /dev/null "http://127.0.0.1:$port/status"; then
        break
    fi
    sleep 0.2
done

export VULCAN_HEDGEDOC_CONFORMANCE="http://127.0.0.1:$port"
if ! cargo test -p vulcan-cli --test hedgedoc_conformance -- --nocapture; then
    echo "--- hedgedoc log ---" >&2
    cat "$work/hedgedoc.log" >&2
    exit 1
fi
