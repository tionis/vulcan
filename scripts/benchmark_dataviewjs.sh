#!/usr/bin/env bash
# Times DataviewJS dashboard renders on generated journal vaults
# (scripts/generate_dataviewjs_vault.py), optionally against a baseline
# binary, and reports each render's peak memory. Each binary gets its own
# copy of each vault, since binaries with different cache schemas cannot
# share one.
#
# usage: scripts/benchmark_dataviewjs.sh [work-dir]
#   BIN=path        binary under test (default: target/release/vulcan)
#   BASE_BIN=path   baseline binary to compare against (optional)
#   DAYS="N ..."    journal sizes in days (default: 730); a lifetime of
#                   daily notes is about 18250 (50 years)
#   RUNS=N          hyperfine runs per dashboard (default: 5)
set -euo pipefail

WORK=${1:-target/bench-dataviewjs}
BIN=$(realpath "${BIN:-target/release/vulcan}")
BASE_BIN=${BASE_BIN:+$(realpath "$BASE_BIN")}
DAYS=${DAYS:-730}
RUNS=${RUNS:-5}
SCRIPTS=$(dirname "$(realpath "$0")")

if ! command -v hyperfine >/dev/null 2>&1; then
  echo "hyperfine is required" >&2
  exit 2
fi
if [[ ! -x "$BIN" ]]; then
  cargo build --release -p vulcan-cli --bin vulcan
fi

# Peak resident memory of one render, in MB.
peak_mb() {
  python3 -c '
import resource, subprocess, sys
subprocess.run(sys.argv[1:], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
print(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss // 1024)' "$@"
}

render() {
  "$1" --vault "$2" note get "$3" --evaluate --dataviewjs on
}

mkdir -p "$WORK"
for days in $DAYS; do
  vault="$WORK/vault-$days"
  python3 "$SCRIPTS/generate_dataviewjs_vault.py" "$vault" --days "$days"
  prepare() {
    rm -rf "$vault-$1"
    cp -a "$vault" "$vault-$1"
    "$2" --vault "$vault-$1" scan --full >/dev/null 2>&1
  }
  prepare test "$BIN"
  [[ -n "$BASE_BIN" ]] && prepare base "$BASE_BIN"

  echo "=== $days days"
  for dashboard in "$vault"/Dashboards/*.md; do
    note="Dashboards/$(basename "$dashboard")"
    commands=("$BIN --vault $vault-test note get '$note' --evaluate --dataviewjs on")
    names=(test)
    memory="test $(peak_mb "$BIN" --vault "$vault-test" note get "$note" --evaluate --dataviewjs on) MB"
    if [[ -n "$BASE_BIN" ]]; then
      commands+=("$BASE_BIN --vault $vault-base note get '$note' --evaluate --dataviewjs on")
      names+=(base)
      memory+=", base $(peak_mb "$BASE_BIN" --vault "$vault-base" note get "$note" --evaluate --dataviewjs on) MB"
      # The rendered output must not change between the binaries.
      if ! cmp -s <(render "$BIN" "$vault-test" "$note") <(render "$BASE_BIN" "$vault-base" "$note"); then
        echo "warning: $note renders differently in the two binaries" >&2
      fi
    fi
    if render "$BIN" "$vault-test" "$note" | grep -q "DataviewJS threw\|Exception generated\|timed out"; then
      echo "warning: $note fails to render with $BIN" >&2
    fi
    echo "== $note (peak memory: $memory)"
    args=()
    for i in "${!commands[@]}"; do
      args+=(--command-name "${names[$i]}" "${commands[$i]}")
    done
    hyperfine -N --warmup 1 --runs "$RUNS" "${args[@]}" 2>&1 | grep -E "^Benchmark|Time|faster" || true
  done
done
