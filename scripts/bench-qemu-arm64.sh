#!/bin/bash
# The ARM64 QEMU performance rig (DEV-31): Breenix and stock Linux in one VM shape.
#
#   scripts/bench-qemu-arm64.sh run --run ID [--count N] [--cases a,b] [--paired [--round-size N]] [--headed]
#   scripts/bench-qemu-arm64.sh provision-linux
#   scripts/bench-qemu-arm64.sh linux-host-check
#   scripts/bench-qemu-arm64.sh build-breenix
#   scripts/bench-qemu-arm64.sh prune
#   scripts/bench-qemu-arm64.sh profile --run ID --cases a,b [--out DIR] [--baseline SERIES]
#
# Holds the Mac's boot slot and the host-wide ARM64 QEMU lock for the whole run, so
# no other lane's VM shares the host while samples are taken, then hands its
# arguments to userspace/commands/bbench/rig.py (profile: userspace/commands/bbench/profile_rig.py, the
# rows on Breenix's profiling kernel). See userspace/commands/bbench/RIG.md for the inputs.
BREENIX_HOST_ENTRY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
BREENIX_HOST_ARGS=("$@")
set -e
BREENIX_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../docker/qemu/lib/qemu-host-lock.sh
source "$BREENIX_ROOT/docker/qemu/lib/qemu-host-lock.sh"

RIG=("$BREENIX_ROOT/userspace/commands/bbench/rig.py" "$@")
case "${1:-}" in
    fetch-linux|ratios|build-breenix|prune) exec python3 "$BREENIX_ROOT/userspace/commands/bbench/rig.py" "$@" ;;
    run|provision-linux|linux-host-check) ;;
    profile)
        shift
        # The profiled kernel is built before the host's QEMU slot is taken.
        python3 "$BREENIX_ROOT/userspace/commands/bbench/profile_rig.py" --build-kernel-only "$@"
        RIG=("$BREENIX_ROOT/userspace/commands/bbench/profile_rig.py" --prebuilt-kernel "$@")
        ;;
    *) echo "usage: $0 run --run ID [...] | profile --run ID --cases a,b [...] | provision-linux | linux-host-check | fetch-linux | build-breenix | prune | ratios LINUX BREENIX" >&2; exit 2 ;;
esac

host_slot_acquire mac-boot
qemu_host_lock_acquire
host_slot_quiet
# Backgrounded and tracked, as in run-arm64-qemu.sh: a signal to this script stops
# the rig (which stops the VMs it started) before the lock is released.
python3 "${RIG[@]}" &
RIG_PID=$!
qemu_host_lock_track_pid "$RIG_PID"
wait "$RIG_PID"
