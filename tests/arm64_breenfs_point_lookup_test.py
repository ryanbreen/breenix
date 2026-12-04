#!/usr/bin/env python3
"""Check the ARM64 production point-edit lookup for a metering-only trap."""

import argparse
from pathlib import Path
import re
import subprocess


def check(kernel, objdump):
    disassembly = subprocess.check_output(
        [objdump, "--disassemble", "--demangle", str(kernel)], text=True
    )
    lookup = None
    found = 0
    traps = []
    for line in disassembly.splitlines():
        if symbol := re.match(r"^[0-9a-f]+ <(.+)>:$", line):
            name = symbol[1]
            lookup = name if name.startswith("kernel::fs::breenfs::btree::search_in::") else None
            found += int(lookup is not None)
        elif lookup and "panic_for_nonpositive_argument" in line:
            traps.append(lookup)
    if not found:
        raise SystemExit("No out-of-line BreenFS point-edit lookup in the production kernel")
    if traps:
        raise SystemExit("Item metering added an integer-log trap to " + ", ".join(traps))
    print(f"{found} BreenFS point-edit lookups have no integer-log trap")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("--objdump", default="llvm-objdump")
    args = parser.parse_args()
    check(args.kernel, args.objdump)
