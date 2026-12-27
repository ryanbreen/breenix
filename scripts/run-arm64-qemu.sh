#!/bin/bash
BREENIX_HOST_ENTRY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
BREENIX_HOST_ARGS=("$@")
# Run Breenix ARM64 kernel in QEMU
#
# Usage: ./scripts/run-arm64-qemu.sh [release|debug]
#
# Environment variables:
#   BREENIX_GRAPHICS=1      - Enable headed display with VirtIO GPU (default: headless)
#   BOOT_TESTS=1            - Enable parallel boot test framework with progress bars
#   BREENIX_NET_DEBUG=1     - Enable network packet capture
#   BREENIX_VIRTIO_TRACE=1  - Enable VirtIO tracing

set -e

BUILD_TYPE="${1:-release}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BREENIX_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# #826/#834/R181: this script's qemu-system-aarch64 boot runs behind the
# host-wide lock in docker/qemu/lib/qemu-host-lock.sh -- #834 extends that
# lock's coverage from docker/qemu/*.sh (its original #826/R181 scope) to
# scripts/ as well.
# shellcheck source=../docker/qemu/lib/qemu-host-lock.sh
source "$BREENIX_ROOT/docker/qemu/lib/qemu-host-lock.sh"

if [ "$BUILD_TYPE" = "debug" ]; then
    KERNEL="$BREENIX_ROOT/target/aarch64-breenix-kernel/debug/kernel-aarch64"
else
    KERNEL="$BREENIX_ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64"
fi

# Feature flags
FEATURES=""
if [ "${BOOT_TESTS:-0}" = "1" ]; then
    FEATURES="--features boot_tests"
    echo "Boot tests enabled - parallel test framework with progress bars"
fi

# Always rebuild kernel to ensure latest changes are included
echo "Building ARM64 kernel ($BUILD_TYPE)..."
if [ "$BUILD_TYPE" = "debug" ]; then
    cargo build --target aarch64-breenix-kernel.json -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64 $FEATURES
else
    cargo build --release --target aarch64-breenix-kernel.json -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64 $FEATURES
fi

# Check for ext2 disk image
EXT2_DISK="$BREENIX_ROOT/target/ext2-aarch64.img"
DISK_OPTS=""
if [ -f "$EXT2_DISK" ]; then
    echo "Found ext2 disk image: $EXT2_DISK"
    DISK_OPTS="-device virtio-blk-device,drive=ext2disk \
        -blockdev driver=file,node-name=ext2file,filename=$EXT2_DISK \
        -blockdev driver=raw,node-name=ext2disk,file=ext2file"
else
    echo "No ext2 disk found - running without userspace"
    DISK_OPTS=""
fi

echo ""
echo "========================================="
echo "  Breenix ARM64 Kernel"
echo "========================================="
echo "Kernel: $KERNEL"
[ -f "$EXT2_DISK" ] && echo "Ext2 disk: $EXT2_DISK"
echo ""
echo "Press Ctrl-A X to exit QEMU"
echo ""

# Network options (SLIRP user-mode networking)
NET_OPTS="-device virtio-net-device,netdev=net0 \
    -netdev user,id=net0,net=10.0.2.0/24,dhcpstart=10.0.2.15"

# Debug options (set BREENIX_NET_DEBUG=1 to enable packet capture)
DEBUG_OPTS=""
if [ "${BREENIX_NET_DEBUG:-0}" = "1" ]; then
    echo "Network debugging enabled - packets logged to /tmp/breenix-packets.pcap"
    DEBUG_OPTS="-object filter-dump,id=dump0,netdev=net0,file=/tmp/breenix-packets.pcap"
fi

# QEMU tracing for VirtIO debugging (set BREENIX_VIRTIO_TRACE=1)
if [ "${BREENIX_VIRTIO_TRACE:-0}" = "1" ]; then
    echo "VirtIO tracing enabled"
    DEBUG_OPTS="$DEBUG_OPTS -trace virtio_*"
fi

# VirtIO GPU and keyboard are always added on ARM64 so the kernel's
# VirtIO MMIO enumeration finds them.  The -display flag controls
# whether a host window is created, not whether the devices exist.
VIRTIO_DISPLAY_OPTS="-device virtio-gpu-device -device virtio-keyboard-device"

if [ "${BREENIX_GRAPHICS:-0}" = "1" ]; then
    echo "Graphics mode enabled - VirtIO GPU with native window"
    # Use Cocoa display on macOS, SDL on Linux
    case "$(uname)" in
        Darwin)
            DISPLAY_OPTS="-display cocoa,show-cursor=on -serial mon:stdio"
            ;;
        *)
            DISPLAY_OPTS="-display sdl -serial mon:stdio"
            ;;
    esac
else
    DISPLAY_OPTS="-nographic"
fi

# #834: this is an interactive display session (Ctrl-A X exits QEMU), but
# it still takes the host-wide lock -- not exempt just because a human, not
# a gate, is driving it. `exec` is dropped because replacing this shell's
# own process image would discard the qemu_host_lock_acquire EXIT trap
# before it could release the lock. A plain foreground launch (no `&`) is
# not a safe substitute for `exec`, though: a SIGTERM/SIGINT delivered to
# just this script's own PID does not propagate to a foreground child on
# its own, so the EXIT trap would run and release the lock while QEMU kept
# running, orphaned and untracked -- reproducing the exact unserialized
# double-boot contention this lock exists to prevent (#834 fix-round F1,
# 2026-09-05). QEMU is backgrounded instead, with its PID handed to
# qemu_host_lock_track_pid so the lock's own EXIT trap kills it before
# releasing the lock on that path, then `wait`ed on so this script still
# blocks in the foreground exactly as before. `0<&0` is required on the
# backgrounded launch: bash redirects a backgrounded command's stdin from
# /dev/null unless the command carries its own explicit stdin redirection,
# and this session's serial monitor needs this script's own stdin attached.
qemu_host_lock_acquire
python3 "$BREENIX_ROOT/scripts/qemu-arm64.py" qemu-system-aarch64 \
    -name "Test: interactive boot" \
    -M virt \
    -cpu cortex-a72 \
    -smp 4 \
    -m 512M \
    $DISPLAY_OPTS \
    $VIRTIO_DISPLAY_OPTS \
    -device virtio-rng-device \
    -kernel "$KERNEL" \
    $DISK_OPTS \
    $NET_OPTS \
    $DEBUG_OPTS \
    0<&0 &
QEMU_PID=$!
qemu_host_lock_track_pid "$QEMU_PID"
wait "$QEMU_PID"
