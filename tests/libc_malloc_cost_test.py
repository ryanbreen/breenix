#!/usr/bin/env python3
"""Cost of one warm malloc/free pair on the allocator's fast path (phase 3 M2).

Builds libc's malloc.rs and alloc_cache.rs at opt-level 3 for ARMv8.0 atomics
(the guest targets are `+v8a`, so no LSE and no RCpc), with a fixture that
reaches the thread cache as libc does: an acquire load of the ready flag, then
the descriptor the thread pointer names.

The check counts, in the compiled `malloc` and `free`, the instructions that
make the fast pair expensive: exclusive loads and stores, other atomic
read-modify-writes, and release stores. The slow paths (`refill`,
`drain_or_put`) are separate functions and are not counted. A thread cache with
one owner needs none of them (STEP_BOUND). origin/main at d20731aa9 has an
acquire compare-exchange loop around each cache edit and a release store to
leave it.

Because that scan stops at the two functions, it also runs a million
malloc(64)/free pairs on one thread and bounds the best of seven runs' retired
instructions per pair (macOS proc_pid_rusage) at PAIR_BOUND. A warm pair that
reached an out-of-line path, such as the central heap's lock and arena walk,
would exceed it. The fixture then measures the same pairs with the cache
bypassed, and the check requires that central pair to exceed the bound, so the
bound is shown to separate the two paths in the build it checks. origin/main
passes the instruction bound (113 per pair on this host) and fails the step
bound; its cost is in the few exclusive and release instructions, which is why
both bounds are needed. Time per pair is printed, not bounded: it depends on
the host's load.
"""
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
SOURCES = ROOT / "libs/libbreenix-libc/src/stdlib"
FIXTURE = ROOT / "tests/fixtures/libc_malloc_cost.rs.in"
STEP_BOUND = 0
# Head retires 121 instructions per warm pair on this host, the central path
# about 270.
PAIR_BOUND = 140
# Exclusive and atomic read-modify-write forms, and store-release.
ATOMIC_STEP = re.compile(
    r"^\s*[0-9a-f]+:\s+(ld[a]?xr[bh]?|ld[a]?xp|st[l]?xr[bh]?|st[l]?xp|cas\w*|swp\w*"
    r"|ld(add|clr|eor|set|smax|smin|umax|umin)\w*|st(add|clr|eor|set|smax|smin|umax|umin)\w*"
    r"|stlr[bh]?|stllr[bh]?|stlur[bh]?)\s")


def functions(disassembly, names):
    """The instruction lines of each Rust function whose path ends in one of
    `names`, under v0 or legacy symbol mangling."""
    found = {}
    current = None
    for line in disassembly.splitlines():
        header = re.match(r"^[0-9a-f]+ <(.*)>:$", line)
        if header:
            symbol = re.sub(r"17h[0-9a-f]{16}E$", "", header.group(1))
            current = next((n for n in names if symbol.endswith(n)), None)
            if current:
                found.setdefault(current, [])
            continue
        if current and line.strip():
            found[current].append(line)
    return found


def main():
    if sys.platform != "darwin" or platform.machine() != "arm64":
        print("libc malloc cost: needs an Apple Silicon host's instruction counter; not run")
        return 0
    with tempfile.TemporaryDirectory(prefix="breenix-malloc-cost-") as temporary:
        directory = Path(temporary)
        (directory / "stdlib").mkdir()
        for name in ("malloc", "alloc_cache"):
            source = (SOURCES / f"{name}.rs").read_text().replace("#[no_mangle]", "")
            (directory / "stdlib" / f"{name}.rs").write_text(source)
        harness = directory / "cost.rs"
        harness.write_text(FIXTURE.read_text())
        binary = directory / "cost"
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-Copt-level=3",
                        "-Ctarget-feature=-lse,-rcpc", str(harness), "-o", str(binary)],
                       check=True)
        disassembly = subprocess.run(["objdump", "-d", "--no-show-raw-insn", str(binary)],
                                     check=True, capture_output=True, text=True).stdout
        output = subprocess.run([str(binary)], check=True, capture_output=True,
                                text=True, timeout=120).stdout
    # v0 mangling: the path segments end ...6stdlib6malloc6malloc / ...4free.
    bodies = functions(disassembly, ("6stdlib6malloc6malloc", "6stdlib6malloc4free"))
    assert len(bodies) == 2, f"malloc and free not found: {sorted(bodies)}"
    failed = False
    for name, lines in sorted(bodies.items()):
        steps = [line.split(":", 1)[1].strip() for line in lines if ATOMIC_STEP.match(line)]
        label = name.rsplit("6malloc", 1)[1].lstrip("0123456789") or "malloc"
        print(f"{label}: {len(lines)} instructions in the function, {len(steps)} atomic or "
              f"release steps (bound {STEP_BOUND}){': ' + '; '.join(steps) if steps else ''}")
        failed |= len(steps) > STEP_BOUND
    print(output, end="")
    if failed:
        print("FAIL: the fast pair still pays atomic or release steps")
        return 1
    cached = int(re.search(r"^instructions per malloc/free pair: (\d+)$", output, re.M).group(1))
    central = int(re.search(r"^instructions per central malloc/free pair: (\d+)$", output,
                            re.M).group(1))
    if cached > PAIR_BOUND:
        print(f"FAIL: a warm pair retires {cached} instructions, over the bound of {PAIR_BOUND}")
        return 1
    if central <= PAIR_BOUND:
        print(f"FAIL: the central pair retires {central} instructions, within the bound of "
              f"{PAIR_BOUND}, so the bound cannot tell a warm pair from one that leaves the cache")
        return 1
    print(f"ok: {cached} instructions per warm pair (bound {PAIR_BOUND}; central pair {central})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
