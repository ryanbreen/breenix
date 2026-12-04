#!/usr/bin/env python3
"""Check the ARM64 production stat and point-edit lookups for metering.

Recovery's metered B-tree stores charge item work with an integer log
(`clz` on ARM64) and calls into the recovery meter. The production stat
(inode and name-bucket) and point-edit lookups must carry neither, nor the
integer-log trap. The recovery evaluator's own lookup is the positive
control: the check fails if it cannot see metering there either.
"""

import argparse
from pathlib import Path
import re
import subprocess

LOOKUP = re.compile(r"kernel::fs::breenfs::btree::(search(?:_in)?)::h[0-9a-f]{16}$")
CALL = re.compile(r"\bbl?\s+0x[0-9a-f]+ <([^>]+)>")
STAT_CALLERS = (
    "kernel::fs::breenfs::ops::NamespaceRoot::inode",
    "kernel::fs::breenfs::ops::NamespaceRoot::bucket",
    "kernel::fs::breenfs::txn::Transaction$LT$S$GT$::change",
    "kernel::fs::breenfs::txn::Transaction$LT$S$GT$::plan_change",
)
CONTROL_CALLER = "kernel::fs::breenfs::recovery_service::evaluate"


def metering(line):
    """A metered instruction: the integer log, a meter call, or its trap."""
    if re.search(r"\tclz\t", line) or "panic_for_nonpositive_argument" in line:
        return True
    call = CALL.search(line)
    return bool(call) and ("recovery_service" in call[1] or "Meter" in call[1])


def unhashed(name):
    return re.sub(r"::h[0-9a-f]{16}", "", name).split(" (")[0]


def check(kernel, objdump):
    disassembly = subprocess.check_output(
        [objdump, "--disassemble", "--demangle", str(kernel)], text=True
    )
    function = None
    metered = {}
    callers = {}
    for line in disassembly.splitlines():
        if symbol := re.match(r"^[0-9a-f]+ <(.+)>:$", line):
            function = symbol[1]
            if LOOKUP.match(function):
                metered[function] = []
            continue
        if function in metered and metering(line):
            metered[function].append(line.strip())
        call = CALL.search(line)
        if call and LOOKUP.match(call[1]) and call[1] != function:
            callers.setdefault(call[1], set()).add(unhashed(function))
    stat = sorted(name for name in metered if callers.get(name, set()) & set(STAT_CALLERS))
    control = [name for name in metered if CONTROL_CALLER in callers.get(name, set())]
    if not stat:
        raise SystemExit("Missing BreenFS stat or point-edit lookups in the production kernel")
    if not control or not all(metered[name] for name in control):
        raise SystemExit("The recovery evaluator's lookup shows no metering: the detector is blind")
    offenders = [f"{name}: {metered[name][0]}" for name in stat if metered[name]]
    if offenders:
        raise SystemExit("Metering on the stat or point-edit lookup path:\n" + "\n".join(offenders))
    print(f"BreenFS stat and point-edit lookups without metering: {len(stat)} instances; "
          f"recovery control metered: {len(control)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("--objdump", default="llvm-objdump")
    args = parser.parse_args()
    check(args.kernel, args.objdump)
