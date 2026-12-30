#!/bin/bash
BREENIX_HOST_ENTRY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
BREENIX_HOST_ARGS=("$@")
# ARM64 Userspace Test Suite Runner
# 
# This script runs a batch of ARM64 userspace tests by modifying the kernel
# to load each test binary directly (instead of init_shell), then running QEMU.
#
# Usage: ./run-aarch64-test-suite.sh [test_name ...] | --all
#
# Examples:
#   ./run-aarch64-test-suite.sh clock_gettime_test fork_test
#   ./run-aarch64-test-suite.sh --all    # Run all tests

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BREENIX_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# #826/R181: this gate's qemu-system-aarch64 boot(s) run behind the
# host-wide lock in lib/qemu-host-lock.sh, so at most one aarch64 QEMU is
# active on this host for the boot's duration.
# shellcheck source=lib/qemu-host-lock.sh
source "$SCRIPT_DIR/lib/qemu-host-lock.sh"
KERNEL_SRC="$BREENIX_ROOT/kernel/src/main_aarch64.rs"
EXT2_DISK="$BREENIX_ROOT/target/ext2-aarch64.img"
# #825: two concurrent runs of this script on the same host each hardcoded
# the identical /tmp/breenix_arm64_test_results path, so one run's rm
# -rf/mkdir could delete and rewrite another run's in-flight results.
# Defaulting to /tmp keeps a caller that leaves it unset byte-identical; a
# concurrent-lane launcher sets this to a per-worktree directory instead.
# NOTE: this script also mutates $KERNEL_SRC in place per test, a separate,
# pre-existing concurrency hazard BREENIX_GATE_TMP does not address --
# disclosed, not fixed, in this change's round doc.
BREENIX_GATE_TMP="${BREENIX_GATE_TMP:-/tmp}"
case "$BREENIX_GATE_TMP" in
    /*) ;;
    *) echo "FAIL: BREENIX_GATE_TMP must be an absolute path, got: $BREENIX_GATE_TMP"; exit 1 ;;
esac

# Output directory for results
RESULTS_DIR="$BREENIX_GATE_TMP/breenix_arm64_test_results"
rm -rf "$RESULTS_DIR"
mkdir -p "$RESULTS_DIR"

# Create a writable copy of the ext2 disk for tests that need write access
# This prevents corruption of the master image while allowing write tests to pass
EXT2_DISK_WRITABLE="$RESULTS_DIR/ext2-writable.img"
echo "Creating writable copy of ext2 disk..."
cp "$(python3 "$BREENIX_ROOT/scripts/test_image.py" aarch64)" "$EXT2_DISK_WRITABLE"

# Get list of tests
if [ "$1" = "--all" ]; then
    # Get all test binaries from ext2 disk
    TESTS=$(docker run --rm --privileged \
        -v "$EXT2_DISK:/ext2.img:ro" \
        alpine:latest \
        sh -c '
            apk add --no-cache e2fsprogs >/dev/null 2>&1
            mkdir -p /mnt/ext2
            mount -o ro /ext2.img /mnt/ext2
            ls /mnt/ext2/usr/libexec/breenix/ 2>/dev/null | grep -E "_test$|^test_" | sort
        ' 2>/dev/null)
elif [ -n "$1" ]; then
    TESTS="$@"
else
    echo "Usage: $0 [test_name ...] | --all"
    echo ""
    echo "Examples:"
    echo "  $0 clock_gettime_test fork_test  # Run specific tests"
    echo "  $0 --all                          # Run all *_test binaries"
    exit 1
fi

# Save original kernel source
cp "$KERNEL_SRC" "$KERNEL_SRC.bak"

# Trap to restore on exit
restore_kernel() {
    if [ -f "$KERNEL_SRC.bak" ]; then
        mv "$KERNEL_SRC.bak" "$KERNEL_SRC"
    fi
}
trap restore_kernel EXIT

# Results tracking
PASSED=0
FAILED=0
SKIPPED=0
PASSED_TESTS=""
FAILED_TESTS=""

run_test() {
    local test_name="$1"
    local output_file="$RESULTS_DIR/${test_name}.txt"

    echo ""
    echo "=========================================="
    echo "Running: $test_name"
    echo "=========================================="

    # Restore original kernel source
    cp "$KERNEL_SRC.bak" "$KERNEL_SRC"

    # Reset writable ext2 disk to clean state for each test
    cp "$(python3 "$BREENIX_ROOT/scripts/test_image.py" aarch64)" "$EXT2_DISK_WRITABLE"
    
    # Modify kernel to load this test using Python for reliable replacement
    python3 - "$KERNEL_SRC" "$test_name" << 'PYTHON'
import sys
import re
kernel_src = sys.argv[1]
test_name = sys.argv[2]
with open(kernel_src, 'r') as f:
    content = f.read()
# Replace the path in run_userspace_from_ext2 call (handles both init_shell and bsh).
#
# This substitution is the ONLY thing that makes each iteration run a different
# test binary. If it does not apply, every "test" below boots the same
# unmodified kernel and the PASS/FAIL this script prints describes that boot
# rather than the named test -- a fake-green generator. So the rewrite is
# asserted rather than attempted: a zero-substitution result aborts.
#
# It is currently a no-op on this tree. `run_userspace_from_ext2` no longer
# exists anywhere under kernel/ (the aarch64 boot launches init via
# `launch_init_from_elf`, and the `testing` profile loads the whole
# boot::test_list::TEST_BINARIES roster through
# `load_test_binaries_from_ext2`), so this script cannot select a single test
# until it is re-plumbed onto whatever the current per-test launch hook is.
content, substitutions = re.subn(
    r'run_userspace_from_ext2\("/bin/(init_shell|bsh)"\)',
    f'run_userspace_from_ext2("/usr/libexec/breenix/{test_name}")',
    content
)
if substitutions == 0:
    sys.stderr.write(
        "ERROR: no run_userspace_from_ext2(\"/bin/init_shell\"|\"/bin/bsh\") call site in "
        f"{kernel_src}.\n"
        "The per-test launch rewrite this script depends on did not apply, so the\n"
        f"boot would run an unmodified kernel and report its result as '{test_name}'.\n"
        "Re-plumb this substitution onto the kernel's current per-test launch hook\n"
        "before using this script.\n"
    )
    sys.exit(1)
with open(kernel_src, 'w') as f:
    f.write(content)
print(f"Modified kernel to load: /usr/libexec/breenix/{test_name}")
PYTHON
    
    # Build (with testing feature to enable exec() and other test syscalls)
    echo "Building kernel..."
    if ! cargo build --release --features testing --target aarch64-breenix-kernel.json \
        -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem \
        -p kernel --bin kernel-aarch64 2>&1 | tail -3; then
        echo "BUILD FAILED for $test_name"
        FAILED=$((FAILED + 1))
        FAILED_TESTS="$FAILED_TESTS $test_name"
        echo "RESULT: BUILD_FAILED" > "$output_file"
        return 1
    fi
    
    # Run QEMU with timeout (using writable ext2 copy to allow write tests)
    echo "Running test..."
    qemu_host_lock_acquire
    timeout 30 python3 "$BREENIX_ROOT/scripts/qemu-arm64.py" qemu-system-aarch64 \
        -M virt -cpu cortex-a72 -m 512 \
        -kernel "$BREENIX_ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64" \
        -display none -no-reboot \
        -device virtio-gpu-device \
        -device virtio-keyboard-device \
        -device virtio-tablet-device \
        -device virtio-blk-device,drive=ext2 \
        -drive if=none,id=ext2,format=raw,file="$EXT2_DISK_WRITABLE" \
        -device virtio-rng-device \
        -device virtio-net-device,netdev=net0 \
        -netdev user,id=net0 \
        -serial file:"$output_file" 2>&1 &
    QEMU_PID=$!
    # F2: registers this PID with the lock's own EXIT trap so a
    # SIGTERM/SIGINT delivered to just this process during the poll below
    # still kills QEMU instead of orphaning it with the lock free.
    qemu_host_lock_track_pid "$QEMU_PID"

    # Wait for test to complete (look for exit marker)
    for i in $(seq 1 25); do
        if grep -qE "exit\([0-9]+\)|Userspace Test Complete|Test Summary|RESULT:" "$output_file" 2>/dev/null; then
            sleep 2
            break
        fi
        sleep 1
    done
    
    kill $QEMU_PID 2>/dev/null || true
    wait $QEMU_PID 2>/dev/null || true
    qemu_host_lock_release

    # Check result
    local exit_code=""
    if grep -qE "exit\(0\)" "$output_file" 2>/dev/null; then
        exit_code="0"
    elif grep -qoE "exit\([0-9]+\)" "$output_file" 2>/dev/null; then
        exit_code=$(grep -oE "exit\([0-9]+\)" "$output_file" | head -1 | grep -oE "[0-9]+")
    fi
    
    if [ "$exit_code" = "0" ]; then
        echo "RESULT: PASS (exit 0)"
        PASSED=$((PASSED + 1))
        PASSED_TESTS="$PASSED_TESTS $test_name"
    elif grep -qE "FAIL|panic|exception|abort|Failed:" "$output_file" 2>/dev/null; then
        echo "RESULT: FAIL"
        FAILED=$((FAILED + 1))
        FAILED_TESTS="$FAILED_TESTS $test_name"
        # Show last 10 lines of output for debugging
        echo "--- Last 10 lines ---"
        tail -10 "$output_file"
    elif grep -qE "Failed to load|not found" "$output_file" 2>/dev/null; then
        echo "RESULT: SKIP (binary not found)"
        SKIPPED=$((SKIPPED + 1))
    else
        echo "RESULT: UNKNOWN"
        SKIPPED=$((SKIPPED + 1))
        # Show last 10 lines
        echo "--- Last 10 lines ---"
        tail -10 "$output_file"
    fi
}

# Change to breenix root for cargo
cd "$BREENIX_ROOT"

# Run each test
for test in $TESTS; do
    run_test "$test"
done

# Summary
echo ""
echo "=========================================="
echo "TEST SUITE SUMMARY"
echo "=========================================="
echo "Passed:  $PASSED"
echo "Failed:  $FAILED"
echo "Unknown: $SKIPPED"
echo "Total:   $((PASSED + FAILED + SKIPPED))"
echo ""
if [ -n "$PASSED_TESTS" ]; then
    echo "PASSED:$PASSED_TESTS"
fi
if [ -n "$FAILED_TESTS" ]; then
    echo "FAILED:$FAILED_TESTS"
fi
echo ""
echo "Results saved in: $RESULTS_DIR"

# Exit with failure if any tests failed
if [ $FAILED -gt 0 ]; then
    exit 1
fi
