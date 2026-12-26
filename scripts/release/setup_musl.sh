#!/bin/sh
# Prepare a GitHub Actions runner to build a static musl Vulcan natively:
# the runner's architecture must match the target (ubuntu-latest for x86_64,
# ubuntu-24.04-arm for aarch64). Writes the compiler settings to $GITHUB_ENV.
set -eu

target=${1:?usage: setup_musl.sh <target>}
case "$target" in
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl) ;;
    *) printf 'Not a supported musl target: %s\n' "$target" >&2; exit 2 ;;
esac
arch=${target%%-*}
if [ "$(uname -m)" != "$arch" ]; then
    printf 'The %s build runs natively; this runner is %s.\n' "$target" "$(uname -m)" >&2
    exit 2
fi

if ! command -v musl-gcc >/dev/null 2>&1; then
    sudo apt-get update
    sudo apt-get install -y musl-tools
fi

variable=$(printf '%s' "$target" | tr '-' '_')
{
    printf 'CC_%s=musl-gcc\n' "$variable"
    # sqlite-vec's amalgamation typedefs uint8_t from the BSD u_int8_t family,
    # which musl declares only in <sys/types.h>, a header it never includes.
    # Macros keep the fix out of assembler sources, which -include would break.
    printf 'CFLAGS_%s=-Du_int8_t=uint8_t -Du_int16_t=uint16_t -Du_int64_t=uint64_t\n' "$variable"
    if [ "$arch" = aarch64 ]; then
        # The same LLVM SLP-vectorizer crash the aarch64 glibc build avoids.
        printf 'RUSTFLAGS=-Cllvm-args=--vectorize-slp=false\n'
    fi
} >> "${GITHUB_ENV:?GITHUB_ENV must name the Actions environment file}"
