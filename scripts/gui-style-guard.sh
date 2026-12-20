#!/usr/bin/env bash
# Run the host tests that draw or measure with the desktop's look under a look other than
# the product's (ruling DEV-541(4)(e)). A behaviour test that fails here and passes under the
# product's look has a style value written into it: fix the test, not the look.
#
# Usage: scripts/gui-style-guard.sh [--look alt|fixture|current] [--list | --scan] [--jobs N]
#
# --list prints the checks it would run; --scan only looks for test code that names the
# product's look (below), without running anything.
#
# BREENIX_LOOK selects the look. bwm's look module (userspace/programs/src/bwm/look.rs) reads it
# when a host test first asks for the look; libbui's theme (libs/libbui/src/theme.rs) reads it
# when a host build compiles, so the guard's libbui builds start in that look. Image builds
# leave it unset, and Breenix programs take `look=` from bwm.conf.
#
# The selection is the host checks that reach either: a Python test that includes
# bwm_look_source, libbui_source, look.rs or theme.rs; a root Rust test that includes look.rs
# or theme.rs; and the crates built on libbui or including its theme. scripts/host-checks.py
# runs them, with its locks and its guard against booting anything, and keeps each check's log
# under target/gui-style-guard/<look>. Root tests that run rustc themselves run with Cargo (below).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

look=alt
list=0
scan=0
jobs=8
while [ $# -gt 0 ]; do
    case "$1" in
        --look) look="${2:?--look needs a name}"; shift 2 ;;
        --list) list=1; shift ;;
        --scan) scan=1; shift ;;
        --jobs) jobs="${2:?--jobs needs a number}"; shift 2 ;;
        *) echo "usage: $0 [--look alt|fixture|current] [--list | --scan] [--jobs N]" >&2; exit 2 ;;
    esac
done
case "$look" in
    alt|fixture|current) ;;
    *) echo "gui-style-guard: unknown look '$look'" >&2; exit 2 ;;
esac

reaches='bwm_look_source|libbui_source|bwm/look\.rs|libbui/src/theme\.rs'
checks=()

# Python tests. The two helpers are libraries, not tests.
while IFS= read -r file; do
    case "$file" in tests/bwm_look_source.py|tests/libbui_source.py) continue ;; esac
    checks+=("python-tests:$file")
done < <(grep -lE "$reaches" tests/*.py | sort)

# Root Rust tests: a file under tests/ that Cargo.toml declares as a test target. host-checks
# runs root tests in a Linux image that has no rustc, so a test that compiles a fixture with
# rustc while it runs is run here with Cargo instead.
native=()
while IFS= read -r file; do
    name="$(basename "$file" .rs)"
    if ! grep -qx "name = \"$name\"" Cargo.toml; then continue; fi
    if grep -q 'Command::new("rustc")' "$file"; then
        native+=("$name")
    else
        checks+=("rust-root-tests:$name")
    fi
done < <(grep -lE 'bwm/look\.rs|libbui/src/theme\.rs' tests/*.rs | sort)

# Crates built on libbui, or that compile its theme themselves.
crates=(rust-crates:libs/libbui rust-crates:libs/breengel rust-crates:libs/libuitest
        rust-host-crates:tools/ui-host-tests rust-crates:tools/gfx-refgen)
for check in "${crates[@]}"; do
    dir="${check#*:}"
    if grep -q libbui "$dir/Cargo.toml" || grep -rqE 'libbui/src/theme\.rs' "$dir/src"; then
        checks+=("$check")
    else
        echo "gui-style-guard: $dir no longer reaches libbui; update the crate list" >&2
        exit 2
    fi
done

if [ "$list" = 1 ]; then
    printf '%s\n' "${checks[@]}"
    for name in "${native[@]}"; do echo "cargo-test:$name"; done
    exit 0
fi

# Running under another look cannot reach a test, or a scene a test renders, that names the
# product's look itself: a restyle would still change what it draws. Tests and their scenes
# take the fixture look or the active one. A line that names the product's look on purpose,
# to compare it with the others, carries `look-guard:ok` and says why.
named=$(grep -rnE 'Theme::current\(\)|Look::CURRENT' --include='*.rs' \
    tests tools/ui-host-tests/tests tools/ui-host-tests/src tools/gfx-refgen/src libs/*/tests \
    userspace/programs/src/uitest_widgets.rs userspace/programs/src/suite_breengel \
    userspace/programs/src/uitest_suite userspace/programs/src/wm_suite \
    | grep -v 'look-guard:ok' || true)
status=0
if [ -n "$named" ]; then
    echo "gui-style-guard: $(printf '%s\n' "$named" | wc -l | tr -d ' ') test lines name the product's look:"
    printf '%s\n' "$named"
    status=1
fi
if [ "$scan" = 1 ]; then exit "$status"; fi

args=()
for check in "${checks[@]}"; do args+=(--check "$check"); done
results="target/gui-style-guard/$look"
mkdir -p "$results"
echo "gui-style-guard: $((${#checks[@]} + ${#native[@]})) checks under look '$look'; logs in $results"
export BREENIX_LOOK="$look" RAYON_NUM_THREADS=8 CARGO_BUILD_JOBS=8
nice -n 15 python3 scripts/host-checks.py run --results "$results" --jobs "$jobs" "${args[@]}" || status=1
for name in "${native[@]}"; do
    log="$results/cargo-test-$name.log"
    if nice -n 15 cargo test -p breenix -j "$jobs" --test "$name" -- --test-threads "$jobs" > "$log" 2>&1; then
        echo "pass         cargo-test:$name"
    else
        echo "fail         cargo-test:$name (log: $log)"
        status=1
    fi
done
exit "$status"
