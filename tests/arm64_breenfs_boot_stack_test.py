#!/usr/bin/env python3
"""Check the ARM64 production kernel's early BreenFS recovery stack budget."""

import argparse
from pathlib import Path
import re
import subprocess


BOOT_PATH = (
    "kernel_main_linked",
    "kernel::fs::vfs::boot::mount_root::",
    "kernel::fs::vfs::format::probe_mount::",
    "kernel::fs::breenfs::boot::mount::",
    "BreenFs$LT$W$GT$::mount_with::",
    "kernel::fs::breenfs::recover::recover_detailed::",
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


def check(kernel, objdump):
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

    stack_size = address("__boot_stack_top") - address("__boot_stack_bottom")
    frames = []
    for name in BOOT_PATH:
        entry = address(name, function=True)
        frames.append(frame_size(dump("--disassemble", f"--start-address={entry}",
                                      f"--stop-address={entry + 64}")))
    # boot.S reserves 272 bytes before saving the first register pair on IRQ.
    minimum = sum(frames) + 272
    report = f"early BreenFS recovery needs at least {minimum} bytes of {stack_size} available"
    if minimum > stack_size:
        raise SystemExit(report + f" (frames: {frames})")
    print(report + f" (frames: {frames})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("--objdump", default="llvm-objdump")
    args = parser.parse_args()
    check(args.kernel, args.objdump)
