#!/usr/bin/env python3
"""Check the ARM64 production stat and point-edit lookups for a metering-only trap."""

import argparse
from pathlib import Path
import re
import subprocess


def check(kernel, objdump):
    disassembly = subprocess.check_output(
        [objdump, "--disassemble", "--demangle", str(kernel)], text=True
    )
    lookup = None
    found = {"search": 0, "search_in": 0}
    traps = []
    for line in disassembly.splitlines():
        if symbol := re.match(r"^[0-9a-f]+ <(.+)>:$", line):
            name = symbol[1]
            match = re.match(r"kernel::fs::breenfs::btree::(search(?:_in)?)::", name)
            lookup = name if match else None
            if match:
                found[match[1]] += 1
        elif lookup and "panic_for_nonpositive_argument" in line:
            traps.append(lookup)
    if not all(found.values()):
        raise SystemExit(f"Missing BreenFS stat or point-edit lookups in the production kernel: {found}")
    if traps:
        raise SystemExit("Item metering added an integer-log trap to " + ", ".join(traps))
    print(f"BreenFS lookups without integer-log traps: {found}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("--objdump", default="llvm-objdump")
    args = parser.parse_args()
    check(args.kernel, args.objdump)
