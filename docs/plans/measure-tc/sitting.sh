#!/bin/bash
# Invoke the whole sitting through deploy-lock.sh run breenix-bench-sitting --.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
cd "$root"

export BREENIX_BENCH_OVERNIGHT_MARKER="$HOME/Library/Caches/fastr-rollout/2026-11-30/podcasts-paused"
export BREENIX_QUIET_MAX_LOAD=9
export BREENIX_RUSTC_PORT_BUILDS="$HOME/Library/Caches/breenix-e25/ak5-gnuhash-20261130"
export BREENIX_K7_STAGE="$HOME/Library/Caches/breenix-e25/ak7-gnuhash-20261130/stage"

wait_to_start() {
    local deadline=$((SECONDS + 525)) clock hhmm load backup
    while ((SECONDS < deadline)); do
        clock=$(TZ=America/New_York date +%H%M)
        hhmm=$((10#$clock))
        load=$(sysctl -n vm.loadavg | awk '{print $2}')
        backup=0
        if pgrep -x restic >/dev/null; then
            backup=1
        else
            [ "$?" -eq 1 ] || return 1
        fi
        if ((hhmm >= 200 && hhmm < 220)) ||
           { ((hhmm >= 2300 || hhmm < 600)) &&
             [[ ! -e "$BREENIX_BENCH_OVERNIGHT_MARKER" ]]; } ||
           [ "$backup" -eq 1 ] ||
           ! awk -v load="$load" 'BEGIN {exit !(load <= 9)}'; then
            echo "Rig start gated at ${clock} ET, load ${load}, backup ${backup}"
            sleep 15
            continue
        fi
        echo "Rig start permitted at ${clock} ET, load ${load}"
        return
    done
    return 75
}

if [ "${1:-}" = --build ]; then
    wait_to_start
    cd "$2"
    export BREENIX_RUST_FORK_LIBRARY="$PWD/rust-fork-e6/library"
    scripts/bench-qemu-arm64.sh build-breenix
    if [ "$PWD" = "$root" ]; then
        mkdir -p target/measure-tc
        scripts/breenix-cc --arch aarch64 -Wall -Wextra -Werror -O2 \
            "$here/child-usage.c" -o target/measure-tc/child-usage
    fi
    exit
fi

if [ "${1:-}" = --launch ]; then
    export BREENIX_BENCH_SOURCE_TREE="$2"
    # Consumed by the sourced host-slot supervisor.
    # shellcheck disable=SC2034
    BREENIX_HOST_ENTRY="$here/sitting.sh"
    # shellcheck disable=SC2034
    BREENIX_HOST_ARGS=("$@")
    source "$root/docker/qemu/lib/qemu-host-lock.sh"
    host_slot_acquire mac-boot
    qemu_host_lock_acquire
    host_slot_quiet
    wait_to_start
    python3 "$here/paired.py" run --run "$3" --paired --count 3 --round-size 3 \
        --bcc-each-pair --cases bcc,bld,bmake,bobj &
    rig_pid=$!
    qemu_host_lock_track_pid "$rig_pid"
    wait "$rig_pid"
    exit
fi

if [ "$#" -ne 3 ]; then
    echo "usage: $0 DETACHED_MAIN BEFORE_RUN AFTER_RUN" >&2
    exit 2
fi
before=$(cd "$1" && pwd -P)
if git -C "$before" symbolic-ref -q HEAD >/dev/null ||
   [ "$(git -C "$before" rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then
    echo "Before must be detached at the fetched origin/main" >&2
    exit 2
fi

run_half() {
    local source="$1" run="$2" series
    "$here/sitting.sh" --launch "$source" "$run"
    series="$HOME/Library/Caches/breenix-devbox/bench-series/$run"
    local inputs=(--file "$series-linux.series.json" --file "$series-breenix.series.json")
    if [ -f "$series-crossover-linux.series.json" ]; then
        inputs+=(--file "$series-crossover-linux.series.json")
    fi
    vigil-cli breenix bench record "${inputs[@]}"
}

run_half "$before" "$2"
run_half "$root" "$3"
