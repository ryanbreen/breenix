#!/usr/bin/env python3
"""Check the ARM64 production kernel's BreenFS recovery and publication stacks."""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]

# The budgets walk the direct-call graph from each root to its leaf, not a
# fixed list: a list missed the frames later commits put between its entries,
# and failed outright once LLVM inlined a listed function.
#
# Boot: kernel_main_linked runs recovery on the boot stack. recover_capped
# holds the recovery body; recover_detailed is its one-line wrapper and the
# leaf when recover_capped is inlined into it.
BOOT_ROOT = "kernel_main_linked"
BOOT_LEAF = (
    "kernel::fs::breenfs::recover::recover_capped::",
    "kernel::fs::breenfs::recover::recover_detailed::",
)
# D10-1R: a writable mount of a one-ROOT volume certifies its cleanup
# schedule inside recovery, on the same stack. The leaf is FrozenCommit::prepare,
# or recovery_service::prepare when LLVM inlines it there. The generic commit,
# space and allocator chain below FrozenCommit::prepare gets the reserve.
SINGLE_ROOT_LEAF = (
    "kernel::fs::breenfs::commit::FrozenCommit::prepare::",
    "kernel::fs::breenfs::recovery_service::prepare::",
)
PUBLICATION_ROOT = "BreenFs$LT$W$GT$::commit_due::"
PUBLICATION_LEAF = ("kernel::fs::breenfs::txn::SpaceState::try_clone::",)
# #3572 (DEV-269): a commit's preparation, and the trial copies that price
# the deletion of orphans unlinked while open, run
# Files::prepare_commit_trimming under commit_generation_attempt; at mount,
# reclaim_orphans prepares the orphan deletion on its private view before it
# commits. Neither call ends at the leaves above. The generic deletion,
# space and allocator chain below it gets the reserve. The name has one
# instance per node store, and either ends the walk.
PREPARE_LEAF = ("kernel::fs::breenfs::ops::Files$LT$S$GT$::prepare_commit_trimming::",)
# The deepest direct-call chain below prepare_commit_trimming, panics left
# out, was 18,608 bytes (publication) and 14,624 bytes (recovery) in a
# static walk of 30fde13dc's production kernel.
PREPARE_RESERVE = 20 * 1024
# The multi-ROOT recovery prepares the orphan deletion on its private view,
# then writes it through commit_prepared_files and write_prepared. Require
# the write below reclaim_orphans because the single-ROOT service can also
# call write_direct. Leave a page for the indirect block-device calls.
# write_direct is generic over its data runs; since #3622 staged checkpoint
# runs (OrderedMap<u64, StagedRun>), LLVM inlines this path's instance, with
# FrozenCommit::prepare, into write_prepared, whose frame then holds both
# (issue #3627). commit_prepared_files is the next caller out.
# The leaf's own direct calls run while its frame is live, so this budget
# also walks the heaviest direct-call chain below the leaf (`below=True`),
# panics left out; the page covers only the indirect calls. #3631 review:
# write_prepared's 7,088-byte frame calls Superblock::encode (4,144 bytes)
# directly, which the page alone did not cover.
ORPHAN_RECOVERY = "kernel::fs::breenfs::recover::reclaim_orphans::"
ORPHAN_WRITE_LEAF = (
    "kernel::fs::breenfs::commit::PreparedCommit::write_direct::",
    "kernel::fs::breenfs::commit::Committer::write_prepared::",
    "kernel::fs::breenfs::commit::Committer::commit_prepared_files::",
)
PUBLICATION_MIN_FREE = 24 * 1024
# BreenFS v2 design 6.1: the worker replays N+1's record without the mount
# lock after N's publication returns. Its deepest leaf is a failed replay's
# view swap (a refusal other than ENOMEM, through fail_away). The chain
# below replay_failed was 4,480 bytes in a static walk of the fixed kernel.
# Run from the tail of write_and_install, the replay's frames stacked on the
# publication's and the worker faulted in its guard page on the rig
# (docs/plans/breenfs-v2/rig-check-2.md).
REPLAY_LEAF = ("kernel::fs::breenfs::vfs::MountState$LT$W$GT$::replay_failed::",)
REPLAY_RESERVE = 8 * 1024


def frame_size(disassembly, required=True):
    """Count AArch64 stack reservations from the LLVM function prologue."""
    size = 0
    for line in disassembly.splitlines():
        if match := re.search(r"\bsub\s+sp, sp, #(0x[0-9a-f]+|\d+)(, lsl #12)?", line):
            size += int(match[1], 0) << (12 if match[2] else 0)
        elif match := re.search(r"\bstp\s+[^\[]+\[sp, #-(0x[0-9a-f]+|\d+)\]!", line):
            size += int(match[1], 0)
        elif re.search(r"\b(?:bl|blr|ret)\s", line):
            break
    if required and not size:
        raise ValueError("expected a stack frame in the function prologue")
    return size


def call_graph(disassembly):
    """Each function's first 64 lines (its prologue) and its direct `bl` callees."""
    prologues, calls = {}, {}
    current = None
    for line in disassembly.splitlines():
        if match := re.match(r"^[0-9a-f]+ <(.+)>:$", line):
            current = match[1]
            prologues[current], calls[current] = [], set()
        elif current is not None:
            if len(prologues[current]) < 64:
                prologues[current].append(line)
            if match := re.search(r"\bbl\s+0x[0-9a-f]+ <(.+?)(?:\+0x[0-9a-f]+)?>$", line):
                calls[current].add(match[1])
    return prologues, calls


def functions_named(prologues, name):
    """Every function called `name`: an exact symbol, or a Rust path with its hash and any LTO suffix."""
    if "::" not in name:
        return [function for function in prologues if function == name]
    pattern = re.escape(name) + r"h[0-9a-f]+(?: \(\.llvm\.\d+\))?$"
    return [function for function in prologues if re.search(pattern, function)]


def function_named(prologues, name):
    """The one function called `name`."""
    found = functions_named(prologues, name)
    if len(found) > 1:
        raise ValueError(f"expected one function for {name}, got {len(found)}")
    return found[0] if found else None


def heaviest_chain(graph, root, leaves):
    """The direct-call chain from `root` to a leaf whose prologue frames sum highest.

    `leaves` lists the leaf and the callers it may be inlined into, deepest
    first; the first one with an out-of-line instance that `root` reaches is
    the leaf, and each of its reached generic instances ends the walk. An
    instance the root does not reach (another caller's monomorphization)
    does not stop the search, so a leaf inlined on this path falls back to
    the caller that holds its frame. Returns
    (total, [(frame, function), ...]). Only `bl` edges are followed: an
    indirect call on the path would hide its callee's frame from the sum.
    """
    prologues, calls = graph
    named_root = function_named(prologues, root)
    if named_root is None:
        raise ValueError(f"expected one function for {root}, got 0")
    present = [set(found) for name in leaves if (found := functions_named(prologues, name))]
    if not present:
        raise ValueError(f"none of {list(leaves)} is out of line")
    for leaf in present:
        if (chain := chain_to(prologues, calls, named_root, leaf)) is not None:
            return chain
    raise ValueError(f"no direct-call path from {named_root} to {sorted(set().union(*present))}")


def chain_to(prologues, calls, root, leaf):
    """`heaviest_chain`'s walk from `root` to the function set `leaf`, or None."""
    frames, best, open_calls = {}, {}, set()

    def frame(function):
        if function not in frames:
            frames[function] = frame_size("\n".join(prologues[function]), required=False)
        return frames[function]

    def walk(function):
        if function in leaf:
            return frame(function), [(frame(function), function)]
        if function in best:
            return best[function]
        if function in open_calls:
            return None
        open_calls.add(function)
        heaviest = None
        for callee in calls[function]:
            if callee in prologues and (found := walk(callee)) and (heaviest is None or found[0] > heaviest[0]):
                heaviest = found
        open_calls.discard(function)
        best[function] = None if heaviest is None else (
            frame(function) + heaviest[0], [(frame(function), function)] + heaviest[1])
        return best[function]

    sys.setrecursionlimit(max(sys.getrecursionlimit(), 20000))
    return walk(root)


def heaviest_below(graph, function):
    """The direct-call chain below `function` (excluding it) whose prologue frames sum highest.

    Panic functions are left out, and a call back into a function already on
    the chain ends that branch. Returns (total, [(frame, function), ...]);
    (0, []) for a function with no direct callees.
    """
    prologues, calls = graph
    frames, best = {}, {}

    def frame(name):
        if name not in frames:
            frames[name] = frame_size("\n".join(prologues[name]), required=False)
        return frames[name]

    def walk(name, open_calls):
        if name in best:
            return best[name]
        open_calls.add(name)
        heaviest = (0, [])
        # Sorted: with cycles cut, the memoized sums depend on visit order.
        for callee in sorted(calls[name]):
            if callee in prologues and callee not in open_calls and "panic" not in callee:
                found = walk(callee, open_calls)
                if found[0] > heaviest[0]:
                    heaviest = found
        open_calls.discard(name)
        best[name] = (frame(name) + heaviest[0], [(frame(name), name)] + heaviest[1])
        return best[name]

    sys.setrecursionlimit(max(sys.getrecursionlimit(), 20000))
    total, chain = walk(function, set())
    return total - frame(function), chain[1:]


def check(kernel, objdump, path):
    def dump(*args):
        return subprocess.check_output([objdump, *args, str(kernel)], text=True)

    symbols = dump("--syms", "--demangle").splitlines()

    def address(name):
        addresses = [int(line.split()[0], 16) for line in symbols if line.endswith(name)]
        if len(addresses) != 1:
            raise ValueError(f"expected one symbol for {name}, got {len(addresses)}")
        return addresses[0]

    graph = call_graph(dump("--disassemble", "--demangle", "--no-show-raw-insn"))

    over = []

    def budget(name, stack_size, root, leaves, reserve, *, via=None, min_free=0, below=False):
        if via is not None:
            _, prefix = heaviest_chain(graph, root, (via,))
            root = via
        else:
            prefix = []
        total, chain = heaviest_chain(graph, root, leaves)
        total += sum(size for size, _ in prefix[:-1])
        chain = prefix[:-1] + chain
        if below:
            extra, tail = heaviest_below(graph, chain[-1][1])
            total += extra
            chain += tail
        used = total + reserve
        free = stack_size - used
        report = (f"{name}: {used} bytes of {stack_size} used, {free} bytes free "
                  f"(minimum {min_free}; reserve {reserve}) "
                  f"(frames: {[size for size, _ in chain]})")
        if free < min_free:
            over.append(report + "\n" + "\n".join(f"  {size:6} {name}" for size, name in chain))
        print(report)

    if path in ("both", "boot"):
        boot_size = address("__boot_stack_top") - address("__boot_stack_bottom")
        # boot.S reserves 272 bytes before saving the first register pair on IRQ.
        budget("early BreenFS recovery", boot_size, BOOT_ROOT, BOOT_LEAF, 272)
        # The IRQ reserve plus 16 KiB for the calls below FrozenCommit::prepare
        # (about 15 KB deepest in a static call-graph walk on 2026-12-04).
        budget("early BreenFS single-root recovery", boot_size, BOOT_ROOT, SINGLE_ROOT_LEAF, 272 + 16384)
        budget("early BreenFS orphan preparation", boot_size, BOOT_ROOT, PREPARE_LEAF, 272 + PREPARE_RESERVE)
        budget("early BreenFS multi-ROOT orphan write", boot_size, BOOT_ROOT, ORPHAN_WRITE_LEAF,
               272 + 4096, via=ORPHAN_RECOVERY, below=True)
    if path in ("both", "publication"):
        # ARM64 kernel_stack.rs gives the worker 128 KiB. Leave a page for
        # the allocator below the space copy, the thread entry and its trap
        # frame. The saved worker fault crossed into the 4 KiB guard.
        budget("BreenFS publication freeze", 128 * 1024, PUBLICATION_ROOT, PUBLICATION_LEAF,
               4096, min_free=PUBLICATION_MIN_FREE)
        budget("BreenFS publication preparation", 128 * 1024, PUBLICATION_ROOT, PREPARE_LEAF,
               4096 + PREPARE_RESERVE, min_free=PUBLICATION_MIN_FREE)
        budget("BreenFS off-lock replay", 128 * 1024, PUBLICATION_ROOT, REPLAY_LEAF,
               REPLAY_RESERVE, min_free=PUBLICATION_MIN_FREE)
    if over:
        raise SystemExit("\n".join(over))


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
