#!/usr/bin/env python3
"""Check that the ARM64 production kernel's hot copy loops start on a 64-byte line.

The user-copy block loops in kernel/src/syscall/userptr.rs (copy-in and
copy-out, 64 bytes per pass) and breenix_kmem_memcpy carry the bulk of read(2)
and write(2). Where a loop's first instruction falls in its 64-byte line moves
with any change to the text linked ahead of it unless the source pins it
(DEV-247(2)). This check disassembles the production kernel and finds each loop
entry as the target of the loop's own backward branch, so it checks the emitted
code rather than a label. memcpy's loops sit at fixed offsets from its entry, so
the entry's alignment pins them.
"""

import argparse
import glob
import os
from pathlib import Path
import re
import shutil
import subprocess


ROOT = Path(__file__).resolve().parents[1]
LINE = 64

# (name, symbol, how the pinned address is found). "loop" is the target of the
# first backward b.hs from the symbol on; "entry" is the symbol itself.
PINS = (
    ("copy-in block loop", "breenix_uaccess_load_block_end", "loop"),
    ("copy-out block loop", "breenix_uaccess_store_block_w7", "loop"),
    ("memcpy entry", "breenix_kmem_memcpy", "entry"),
)

INSN = re.compile(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$")


def loop_entry(disassembly):
    """The target of the first backward b.hs in a disassembly listing."""
    for line in disassembly.splitlines():
        found = INSN.match(line)
        if not found or found[2] != "b.hs":
            continue
        at = int(found[1], 16)
        target = int(found[3].split()[0], 16)
        if target < at:
            return target
    raise ValueError("no backward b.hs after the symbol")


def failures(found):
    """Each (name, address) whose address is not on a 64-byte line."""
    return [(name, address) for name, address in found if address % LINE]


def find_objdump():
    if path := shutil.which("llvm-objdump"):
        return path
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], cwd=ROOT, text=True).strip()
    candidates = sorted(glob.glob(f"{sysroot}/lib/rustlib/*/bin/llvm-objdump"))
    if not candidates:
        raise SystemExit("llvm-objdump not found on PATH or in the toolchain (rustup component llvm-tools)")
    return candidates[0]


def check(kernel, objdump):
    def dump(*args):
        return subprocess.check_output([objdump, *args, str(kernel)], text=True)

    symbols = dump("--syms").splitlines()

    def address(name):
        addresses = {int(line.split()[0], 16) for line in symbols if line.split()[-1:] == [name]}
        if len(addresses) != 1:
            raise ValueError(f"expected one address for {name}, got {len(addresses)}")
        return addresses.pop()

    found = []
    for name, symbol, kind in PINS:
        start = address(symbol)
        if kind == "entry":
            pinned = start
        else:
            pinned = loop_entry(dump("--disassemble", "--no-show-raw-insn",
                                     f"--start-address={start}", f"--stop-address={start + 128}"))
        print(f"{name}: {pinned:#x}, offset {pinned % LINE:#x} in its {LINE}-byte line")
        found.append((name, pinned))
    bad = failures(found)
    if bad:
        raise SystemExit("not on a 64-byte line: " + ", ".join(name for name, _ in bad))


def self_test():
    """The check goes red on a misaligned loop and green on an aligned one."""
    listing = ("ffff000040679bb4:      \tcmp\tx2, #0x40\n"
               "ffff000040679bb8:      \tb.hs\t0xffff000040679b78 <breenix_uaccess_store_head+0x20>\n"
               "ffff000040679bbc:      \tcbz\tx2, 0xffff000040679b10 <breenix_uaccess_store+0x24>\n")
    assert loop_entry(listing) == 0xffff000040679b78
    assert failures([("loop", 0xffff000040679b78)]) == [("loop", 0xffff000040679b78)]
    assert failures([("loop", 0xffff000040679b40)]) == []
    forward = "ffff000040679a00:      \tb.hs\t0xffff000040679a40 <x>\n"
    try:
        loop_entry(forward)
    except ValueError:
        pass
    else:
        raise AssertionError("a forward b.hs is not a loop entry")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path, nargs="?",
                        help="kernel ELF (defaults to BREENIX_ARM_KERNEL or a production build)")
    parser.add_argument("--objdump", default=None)
    args = parser.parse_args()
    self_test()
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
    check(kernel, args.objdump or find_objdump())
