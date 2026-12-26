#!/bin/sh
# Check that a static musl Vulcan binary has no dynamic dependencies and runs
# in an alpine:latest container: version, help, a vault scan, a search, links
# and the JavaScript runtime.
set -eu

binary=${1:?usage: smoke_alpine.sh <vulcan binary> [image]}
image=${2:-alpine:latest}
binary=$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")

# A static executable has neither an interpreter nor shared library entries.
if readelf -lW "$binary" | grep -q 'Requesting program interpreter'; then
    printf '%s is dynamically linked.\n' "$binary" >&2
    exit 1
fi
if readelf -dW "$binary" | grep -q '(NEEDED)'; then
    printf '%s needs shared libraries.\n' "$binary" >&2
    exit 1
fi

docker run --rm -v "$binary:/usr/local/bin/vulcan:ro" "$image" /bin/sh -euxc '
vulcan --version
vulcan hub inbox --help >/dev/null
vault=$(mktemp -d)
printf "# Alpha\n\nLinks to [[Beta]] with #smoke.\n" > "$vault/Alpha.md"
printf -- "---\nstatus: draft\n---\n# Beta\n\nThe musl smoke note.\n" > "$vault/Beta.md"
vulcan --root "$vault" --output json init >/dev/null
vulcan --root "$vault" --output json index scan
vulcan --root "$vault" --output json search musl | grep -q Beta.md
vulcan --root "$vault" --output json backlinks Beta | grep -q Alpha.md
test "$(vulcan --root "$vault" run -e "[1, 2, 3].map(n => n * 2).join()")" = "2,4,6"
'
