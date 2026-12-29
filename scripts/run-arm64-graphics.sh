#!/bin/bash
BREENIX_HOST_ENTRY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
BREENIX_HOST_ARGS=("$@")
# Run Breenix ARM64 kernel with graphics in QEMU
#
# Usage: ./scripts/run-arm64-graphics.sh [release|debug]
#
# This version enables VirtIO GPU for graphical output.
# Use Cocoa display on macOS, or SDL on Linux.
# If a test disk exists, it will be loaded for userspace programs.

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

# Build kernel (always rebuild to pick up changes)
echo "Building ARM64 kernel ($BUILD_TYPE)..."
if [ "$BUILD_TYPE" = "debug" ]; then
    cargo build --target aarch64-breenix-kernel.json -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64 $FEATURES
else
    cargo build --release --target aarch64-breenix-kernel.json -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64 $FEATURES
fi

# Prefer ext2 disk image (for /usr/libexec/breenix/init_shell); fall back to BXTEST disk
EXT2_DISK="$BREENIX_ROOT/target/ext2-aarch64.img"
TEST_DISK="$BREENIX_ROOT/target/aarch64_test_binaries.img"
DISK_OPTS=""
if [ -f "$EXT2_DISK" ]; then
    echo "Found ext2 disk image: $EXT2_DISK"
    DISK_OPTS="-device virtio-blk-device,drive=ext2disk \
        -blockdev driver=file,node-name=ext2file,filename=$EXT2_DISK \
        -blockdev driver=raw,node-name=ext2disk,file=ext2file"
elif [ -f "$TEST_DISK" ]; then
    echo "Found BXTEST disk with userspace binaries: $TEST_DISK"
    DISK_OPTS="-device virtio-blk-device,drive=testdisk \
        -blockdev driver=file,node-name=testfile,filename=$TEST_DISK \
        -blockdev driver=raw,node-name=testdisk,file=testfile"
else
    echo "No ext2/BXTEST disk found"
    DISK_OPTS="-device virtio-blk-device,drive=empty \
        -blockdev driver=file,node-name=nullfile,filename=/dev/null \
        -blockdev driver=raw,node-name=empty,file=nullfile"
fi

echo ""
echo "========================================="
echo "  Breenix ARM64 Kernel"
echo "========================================="
echo "Kernel: $KERNEL"
if [ -f "$EXT2_DISK" ]; then
    echo "Ext2 disk: $EXT2_DISK"
elif [ -f "$TEST_DISK" ]; then
    echo "Test disk: $TEST_DISK"
fi
echo ""
echo "Press Ctrl-A X to exit QEMU"
echo ""

# Determine display backend based on OS
case "$(uname)" in
    Darwin)
        DISPLAY_OPT="-display cocoa,show-cursor=on"
        ;;
    *)
        DISPLAY_OPT="-display sdl"
        ;;
esac

# Run QEMU with:
# - VirtIO GPU device (MMIO) for framebuffer
# - Serial output to terminal (mon:stdio)
# - VirtIO block device (MMIO) for test disk
# - VirtIO net device (MMIO)
# - VirtIO keyboard device (MMIO) for keyboard input
# NOTE: Use -device virtio-*-device (MMIO) not virtio-*-pci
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
    -name "Test: graphics boot" \
    -M virt \
    -cpu cortex-a72 \
    -m 512M \
    -serial mon:stdio \
    -device virtio-gpu-device \
    $DISPLAY_OPT \
    $DISK_OPTS \
    -device virtio-rng-device \
    -device virtio-net-device,netdev=net0 \
    -netdev user,id=net0 \
    -device virtio-keyboard-device \
    -kernel "$KERNEL" \
    0<&0 &
QEMU_PID=$!
qemu_host_lock_track_pid "$QEMU_PID"
wait "$QEMU_PID"
