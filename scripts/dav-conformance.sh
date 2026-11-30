#!/usr/bin/env bash
# Run the CalDAV/CardDAV conformance test (vulcan-app/src/pim/dav/live_tests.rs)
# against a throwaway Radicale server.
#
#   scripts/dav-conformance.sh            # needs `radicale` on PATH or RADICALE
#   RADICALE="python3 -m radicale" scripts/dav-conformance.sh
#
# To test another server, skip this script and run the test with
# VULCAN_TEST_DAV_URL, VULCAN_TEST_DAV_USER and VULCAN_TEST_DAV_PASSWORD set
# for an account without collections named vulcan-calendar/vulcan-contacts:
#   cargo test -p vulcan-app --lib pim::dav::live_tests -- --ignored
set -euo pipefail

radicale=${RADICALE:-radicale}
port=${VULCAN_TEST_DAV_PORT:-5232}
work=$(mktemp -d)
trap 'kill "${server:-0}" 2>/dev/null || true; rm -rf "$work"' EXIT

printf 'conformance:conformance-password\n' >"$work/users"
cat >"$work/config" <<EOF
[server]
hosts = 127.0.0.1:$port
[auth]
type = htpasswd
htpasswd_filename = $work/users
htpasswd_encryption = plain
[storage]
filesystem_folder = $work/collections
[rights]
type = owner_only
EOF

$radicale --config "$work/config" >"$work/radicale.log" 2>&1 &
server=$!
for _ in $(seq 1 50); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
        break
    fi
    sleep 0.2
done

export VULCAN_TEST_DAV_URL="http://127.0.0.1:$port/"
export VULCAN_TEST_DAV_USER=conformance
export VULCAN_TEST_DAV_PASSWORD=conformance-password
if ! cargo test -p vulcan-app --lib pim::dav::live_tests -- --ignored; then
    echo "--- radicale log ---" >&2
    cat "$work/radicale.log" >&2
    exit 1
fi
