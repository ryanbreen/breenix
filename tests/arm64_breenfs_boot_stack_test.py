#!/usr/bin/env python3
"""Check the ARM64 production kernel's BreenFS recovery and publication stacks."""

import argparse
import os
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).resolve().parents[1]

BOOT_PATH = (
    "kernel_main_linked",
    "kernel::fs::vfs::boot::mount_root::",
    "kernel::fs::vfs::format::probe_mount::",
    "kernel::fs::breenfs::boot::mount::",
    "BreenFs$LT$W$GT$::mount_with::",
    "kernel::fs::breenfs::recover::recover_detailed::",
)
# D10-1R: a writable mount of a one-ROOT volume certifies its cleanup
# schedule inside recover_detailed, on the same stack. This is the deepest
# direct-call chain into it (a promotion trial). The generic commit, space
# and allocator chain below FrozenCommit::prepare gets the reserve.
SINGLE_ROOT_PATH = BOOT_PATH + (
    "kernel::fs::breenfs::recovery_service::evaluate::",
    "kernel::fs::breenfs::recovery_service::promotion::",
    "kernel::fs::breenfs::recovery_service::retry::",
    "kernel::fs::breenfs::recovery_service::prepare::",
    "kernel::fs::breenfs::commit::FrozenCommit::prepare::",
)
PUBLICATION_PATH = (
    "BreenFs$LT$W$GT$::commit_due::",
    "BreenFs$LT$W$GT$::commit_generation_up_to::",
    "BreenFs$LT$W$GT$::freeze::",
    "Files$LT$S$GT$::fork_restartable::",
    "Transaction$LT$S$GT$::fork_restartable::",
    "Transaction$LT$S$GT$::copy_unfrozen::",
    "kernel::fs::breenfs::txn::SpaceState::try_clone::",
)


def frame_size(disassembly):
    """Count AArch64 stack reservations from the LLVM function prologue."""
    size = 0
    for line in disassembly.splitlines():
        if match := re.search(r"\bsub\s+sp, sp, #(0x[0-9a-f]+|\d+)(, lsl #12)?", line):
            size += int(match[1], 0) << (12 if match[2] else 0)
        elif match := re.search(r"\bstp\s+[^\[]+\[sp, #-(0x[0-9a-f]+|\d+)\]!", line):
            size += int(match[1], 0)
        elif re.search(r"\b(?:bl|blr|ret)\s", line):
            break
    if not size:
        raise ValueError("expected a stack frame in the function prologue")
    return size


def check(kernel, objdump, path):
    def dump(*args):
        return subprocess.check_output([objdump, *args, str(kernel)], text=True)

    symbols = dump("--syms", "--demangle").splitlines()

    def address(name, function=False):
        addresses = [
            int(line.split()[0], 16)
            for line in symbols
            if (not function or re.search(r"\sF\s", line))
            and (line.endswith(name) if "::" not in name else re.search(re.escape(name) + r"h[0-9a-f]+(?: |$)", line))
        ]
        if len(addresses) != 1:
            raise ValueError(f"expected one symbol for {name}, got {len(addresses)}")
        return addresses[0]

    def budget(name, stack_size, functions, reserve):
        frames = []
        for symbol in functions:
            entry = address(symbol, function=True)
            frames.append(frame_size(dump("--disassemble", f"--start-address={entry}",
                                          f"--stop-address={entry + 64}")))
        total = sum(frames) + reserve
        report = f"{name}: {total} bytes of {stack_size} available (frames: {frames})"
        if total > stack_size:
            raise SystemExit(report)
        print(report)

    if path in ("both", "boot"):
        boot_size = address("__boot_stack_top") - address("__boot_stack_bottom")
        # boot.S reserves 272 bytes before saving the first register pair on IRQ.
        budget("early BreenFS recovery", boot_size, BOOT_PATH, 272)
        # The IRQ reserve plus 16 KiB for the calls below FrozenCommit::prepare
        # (about 15 KB deepest in a static call-graph walk on 2026-12-04).
        budget("early BreenFS single-root recovery", boot_size, SINGLE_ROOT_PATH, 272 + 16384)
    if path in ("both", "publication"):
        # ARM64 kernel_stack.rs gives the worker 128 KiB. Leave a page for
        # the allocator below the space copy, the thread entry and its trap
        # frame. The saved worker fault crossed into the 4 KiB guard.
        budget("BreenFS publication freeze", 128 * 1024, PUBLICATION_PATH, 4096)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path, nargs="?",
                        help="kernel ELF (defaults to BREENIX_ARM_KERNEL or a production build)")
    parser.add_argument("--objdump", default="llvm-objdump")
    parser.add_argument("--path", choices=("boot", "publication", "both"), default="both")
    args = parser.parse_args()
    kernel = args.kernel
    if kernel is None:
        if override := os.environ.get("BREENIX_ARM_KERNEL"):
            kernel = Path(override)
        else:
            target = ROOT / "target/host-checks/kernel-arm64"
            subprocess.run(["cargo", "build", "--release", "--target", "aarch64-breenix-kernel.json",
                            "-Z", "build-std=core,alloc", "-Z", "build-std-features=compiler-builtins-mem",
                            "-p", "kernel", "--bin", "kernel-aarch64", "--target-dir", target],
                           cwd=ROOT, check=True)
            kernel = target / "aarch64-breenix-kernel/release/kernel-aarch64"
    check(kernel, args.objdump, args.path)
