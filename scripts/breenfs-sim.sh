#!/usr/bin/env bash
# breenfs-sim: the BreenFS simulator (tools/breenfs-sim/README.md).
#
#   scripts/breenfs-sim.sh quick [--variant NAME] [--json OUT]
#   scripts/breenfs-sim.sh full  [--json OUT]
#   scripts/breenfs-sim.sh run|crash|enospc|diff ...   (passed to the binary)
#
# quick: an incremental build, then the eight bbench disk rows at reduced scale
# (3 fresh samples, medians) and the small crash set. full: full-scale rows
# (5 samples), 21-round aging on one mount, the bounded crash set, ENOSPC and
# the named fault sites.
#
# --variant NAME applies tools/breenfs-sim/variants/NAME.patch (a patch
# against the repository root) to a copy of the sources, builds that copy in
# its own target directory, runs quick on both and prints `diff`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SIM="$ROOT/tools/breenfs-sim"
CACHE="${BREENFS_SIM_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/breenfs-sim}"

build() { # build DIR TARGET_DIR -> path of the binary
    local dir="$1" target="$2"
    (cd "$dir" && CARGO_TARGET_DIR="$target" cargo build --release --quiet) >&2
    echo "$target/release/breenfs-sim"
}

mode="${1:-}"
shift || true
case "$mode" in
quick | full) ;;
run | sitting | crash | land-once | enospc | diff | fault | calibration | calibrate-sequential)
    exec "$(build "$SIM" "$SIM/target")" "$mode" "$@"
    ;;
*)
    sed -n '2,15p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac

variant=""
json=""
while [ $# -gt 0 ]; do
    case "$1" in
    --variant) variant="$2"; shift 2 ;;
    --json) json="$2"; shift 2 ;;
    *) echo "breenfs-sim.sh: unknown option $1" >&2; exit 2 ;;
    esac
done

mkdir -p "$CACHE"
started=$(date +%s)
base_bin="$(build "$SIM" "$SIM/target")"
base_json="${json:-$CACHE/$mode-baseline.json}"
BREENFS_SIM_VARIANT=baseline "$base_bin" "$mode" --json "$base_json"

if [ -n "$variant" ]; then
    [ "$mode" = quick ] || { echo "--variant runs with quick" >&2; exit 2; }
    patch="$SIM/variants/$variant.patch"
    [ -f "$patch" ] || { echo "no variant patch $patch" >&2; exit 2; }
    copy="$CACHE/variants/$variant/src"
    mkdir -p "$copy"
    # The trees the simulator compiles (kernel source, libraries, tools),
    # copied with their times so the variant's build stays incremental.
    for tree in kernel libs tools .cargo; do
        rsync -a --delete --exclude target --exclude .git "$ROOT/$tree/" "$copy/$tree/"
    done
    cp -p "$ROOT/rust-toolchain.toml" "$copy/"
    (cd "$copy" && git apply --unsafe-paths --directory=. "$patch")
    variant_bin="$(build "$copy/tools/breenfs-sim" "$CACHE/variants/$variant/target")"
    variant_json="$CACHE/quick-$variant.json"
    BREENFS_SIM_VARIANT="$variant" "$variant_bin" quick --json "$variant_json"
    echo
    echo "baseline -> $variant"
    "$base_bin" diff "$base_json" "$variant_json"
fi
echo "$mode: $(( $(date +%s) - started )) s including the build"
