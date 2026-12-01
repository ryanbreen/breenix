#!/bin/bash
# Run both ARM64 QEMU series and record them together in Vigil.
# Invoke under deploy-lock.sh run breenix-bench-sitting --.
set -euo pipefail
if [ "$#" -ne 2 ]; then
    echo "usage: $0 RUN_ID DETACHED_ORIGIN_MAIN_WORKTREE" >&2
    exit 2
fi

rig_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
run="$1"
source_tree="$(cd "$2" && pwd -P)"
source_head="$(git -C "$source_tree" rev-parse HEAD)"
if git -C "$source_tree" symbolic-ref -q HEAD >/dev/null ||
   [ "$source_head" != "$(git -C "$rig_root" rev-parse origin/main)" ]; then
    echo "$source_tree must be detached at origin/main" >&2
    exit 2
fi

BREENIX_BENCH_SOURCE_TREE="$source_tree" "$rig_root/scripts/bench-qemu-arm64.sh" run --run "$run"
series="$HOME/Library/Caches/breenix-devbox/bench-series/$run"
vigil-cli breenix bench record --file "$series-breenix.series.json" --file "$series-linux.series.json"
