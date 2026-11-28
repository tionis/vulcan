#!/usr/bin/env bash
# Times DataviewJS dashboard renders on a generated journal vault
# (scripts/generate_dataviewjs_vault.py), optionally against a baseline
# binary. Each binary gets its own copy of the vault, since binaries with
# different cache schemas cannot share one.
#
# usage: scripts/benchmark_dataviewjs.sh [work-dir]
#   BIN=path        binary under test (default: target/release/vulcan)
#   BASE_BIN=path   baseline binary to compare against (optional)
#   DAYS=N          journal days to generate (default: 730)
#   RUNS=N          hyperfine runs per dashboard (default: 10)
set -euo pipefail

WORK=${1:-target/bench-dataviewjs}
BIN=$(realpath "${BIN:-target/release/vulcan}")
BASE_BIN=${BASE_BIN:+$(realpath "$BASE_BIN")}
DAYS=${DAYS:-730}
RUNS=${RUNS:-10}
SCRIPTS=$(dirname "$(realpath "$0")")

if ! command -v hyperfine >/dev/null 2>&1; then
  echo "hyperfine is required" >&2
  exit 2
fi
if [[ ! -x "$BIN" ]]; then
  cargo build --release -p vulcan-cli --bin vulcan
fi

mkdir -p "$WORK"
python3 "$SCRIPTS/generate_dataviewjs_vault.py" "$WORK/vault" --days "$DAYS"
prepare() {
  rm -rf "$WORK/$1"
  cp -a "$WORK/vault" "$WORK/$1"
  "$2" --vault "$WORK/$1" scan --full >/dev/null
}
prepare test "$BIN"
[[ -n "$BASE_BIN" ]] && prepare base "$BASE_BIN"

for dashboard in "$WORK"/vault/Dashboards/*.md; do
  note="Dashboards/$(basename "$dashboard")"
  commands=("$BIN --vault $WORK/test note get '$note' --evaluate --dataviewjs on")
  names=(test)
  if [[ -n "$BASE_BIN" ]]; then
    commands+=("$BASE_BIN --vault $WORK/base note get '$note' --evaluate --dataviewjs on")
    names+=(base)
    # The rendered output must not change between the binaries.
    if ! cmp -s <("$BIN" --vault "$WORK/test" note get "$note" --evaluate --dataviewjs on) \
                <("$BASE_BIN" --vault "$WORK/base" note get "$note" --evaluate --dataviewjs on); then
      echo "warning: $note renders differently in the two binaries" >&2
    fi
  fi
  echo "== $note"
  args=()
  for i in "${!commands[@]}"; do
    args+=(--command-name "${names[$i]}" "${commands[$i]}")
  done
  hyperfine -N --warmup 2 --runs "$RUNS" "${args[@]}" 2>&1 | grep -E "^Benchmark|Time|faster" || true
done
