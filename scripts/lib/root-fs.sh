#!/usr/bin/env bash
# Write the suite boot target, which carries the root declaration, onto the staged root.
root_fs_stage_suite() {
    if [ "$MODE" = suite ]; then
        # The first suite runs from fw_cfg; the list on the disk tells each suite which runs next.
        SEQUENCE=
        if [[ "$SUITE" == *,* ]]; then SEQUENCE="$SUITE"; fi
        if [[ ",$SUITE," =~ ,(rust-host|cxx-runtime|llvm|dynamic|rustc|rust-link|cargo|self-host), ]]; then
            python3 "$ROOT/scripts/rust_host_stage.py" --arch aarch64 --image "$WRITABLE" --suite "$SUITE"
        fi
        "$ROOT/scripts/write-boot-target.sh" "$WRITABLE" "${SUITE%%,*}" \
            "$ROOT/userspace/programs/aarch64/suite-${SUITE%%,*}.elf" "$SEQUENCE" "$ONLY" "$PACE" "$ROOT_FS" \
            "$ROOT/userspace/programs/target/hosted/aarch64-breenix-hosted/release/suite-cxx-runtime"
    fi
}

# Prepare the staged root and construct the existing QEMU root drive arguments.
root_fs_prepare() {
    if [ "$ROOT_FS" = breenfs ]; then
        if [ "$MODE" != suite ] || [[ ",$SUITE," != *,filesystem,* ]]; then
            run_build cargo build --release --manifest-path "$ROOT/tools/breenfs/Cargo.toml" --bin breenfs-extract
        fi
        local breenfs_root="${WRITABLE%/*}/breenfs-writable.img"
        run_build bash "$ROOT/scripts/create-breenfs-root.sh" "$WRITABLE" "$breenfs_root"
        WRITABLE="$breenfs_root"
    fi
    ROOT_DRIVE="if=none,id=ext2,format=raw,file=$WRITABLE"
    if [ "$MODE" != tests ]; then
        ROOT_DRIVE+=",cache=unsafe,aio=threads"
    fi
}

root_fs_scratch() {
    BREENFS_SCRATCH_ARGS=()
    local scratch
    if [ "$MODE" = suite ] && [[ "${MILESTONE:-}" = toolchain/c-workload-on-box || "${MILESTONE:-}" = toolchain/kernel-assembly ]]; then
        scratch="${WRITABLE%/*}/toolchain-scratch.img"
    elif [ "$MODE" = suite ] && [[ ",$SUITE," == *,self-host,* ]]; then
        scratch="${WRITABLE%/*}/self-host-scratch.img"
    elif [ "$MODE" = suite ] && [[ ",$SUITE," == *,filesystem,* ]]; then
        scratch="${WRITABLE%/*}/breenfs-scratch.img"
    else
        return 0
    fi
    if [ -n "$scratch" ]; then
        # QEMU allocates MMIO downward, so discovery finds scratch after the other fixtures.
        BREENFS_SCRATCH_ARGS=(-device virtio-blk-device,drive=breenfs-scratch
            -drive "if=none,id=breenfs-scratch,format=raw,file=$scratch")
    fi
}
