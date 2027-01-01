#!/usr/bin/env python3
"""Check the ARM64 production kernel's BreenFS recovery and publication stacks."""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]

# The budgets walk the direct-call graph from each root, through its leaf, to
# the heaviest path below the leaf, not a fixed list: a list missed the frames
# later commits put between its entries, and failed outright once LLVM
# inlined a listed function. The leaf picks which path a budget is about;
# everything the leaf calls directly is counted under it, panics left out.
# The reserves cover only what a direct-call walk cannot see: an interrupt's
# frame, and the indirect calls (the block device's) below the path.
# #3634 review: each reserve below a leaf used to be a guess from a walk
# that reused results across ancestors and counted a recursion once; walked
# for real, the paths below the leaves were up to 33 KB against 16-20 KiB
# reserves (DEV-310(7)).
#
# Boot: kernel_main_linked runs recovery on the boot stack. recover_capped
# holds the recovery body; recover_detailed is its one-line wrapper and the
# leaf when recover_capped is inlined into it. Walked below, this budget
# includes what recover_capped calls: journal replay, the single-ROOT
# evaluation and service, and orphan reclaim.
BOOT_ROOT = "kernel_main_linked"
BOOT_LEAF = (
    "kernel::fs::breenfs::recover::recover_capped::",
    "kernel::fs::breenfs::recover::recover_detailed::",
)
# boot.S reserves 272 bytes before saving the first register pair on IRQ,
# and a page covers the indirect block-device calls.
BOOT_RESERVE = 272 + 4096
# D10-1R: a writable mount of a one-ROOT volume certifies its cleanup
# schedule inside recovery, on the same stack. The leaf is FrozenCommit::prepare,
# or the trial it is inlined into: recovery_service::prepare_into, which the
# evaluation's producers call, or recovery_service::prepare.
SINGLE_ROOT_LEAF = (
    "kernel::fs::breenfs::commit::FrozenCommit::prepare::",
    "kernel::fs::breenfs::recovery_service::prepare_into::",
    "kernel::fs::breenfs::recovery_service::prepare::",
)
PUBLICATION_ROOT = "BreenFs$LT$W$GT$::commit_due::"
PUBLICATION_LEAF = ("kernel::fs::breenfs::txn::SpaceState::try_clone::",)
# #3572 (DEV-269): a commit's preparation, and the trial copies that price
# the deletion of orphans unlinked while open, run
# Files::prepare_commit_trimming under commit_generation_attempt; at mount,
# reclaim_orphans prepares the orphan deletion on its private view before it
# commits. The name has one instance per node store, and either ends the
# path to the leaf.
PREPARE_LEAF = ("kernel::fs::breenfs::ops::Files$LT$S$GT$::prepare_commit_trimming::",)
# The multi-ROOT recovery prepares the orphan deletion on its private view,
# then writes it through commit_prepared_files and write_prepared. Require
# the write below reclaim_orphans because the single-ROOT service can also
# call write_direct. write_direct is generic over its data runs; since #3622
# staged checkpoint runs (OrderedMap<u64, StagedRun>), LLVM inlines this
# path's instance, with FrozenCommit::prepare, into write_prepared, whose
# frame then holds both (issue #3627). commit_prepared_files is the next
# caller out. #3631 review: write_prepared's 7,088-byte frame calls
# Superblock::encode (4,144 bytes) directly.
ORPHAN_RECOVERY = "kernel::fs::breenfs::recover::reclaim_orphans::"
ORPHAN_WRITE_LEAF = (
    "kernel::fs::breenfs::commit::PreparedCommit::write_direct::",
    "kernel::fs::breenfs::commit::Committer::write_prepared::",
    "kernel::fs::breenfs::commit::Committer::commit_prepared_files::",
)
# ARM64 kernel_stack.rs gives the worker 128 KiB. A page covers the thread
# entry, its trap frame and the indirect calls; the saved worker fault
# crossed into the 4 KiB guard, so each path keeps 24 KiB free besides.
PUBLICATION_RESERVE = 4096
PUBLICATION_MIN_FREE = 24 * 1024
# BreenFS v2 design 6.1: the worker replays N+1's record without the mount
# lock after N's publication returns. Its deepest leaf is a failed replay's
# view swap (a refusal other than ENOMEM, through fail_away). Run from the
# tail of write_and_install, the replay's frames stacked on the
# publication's and the worker faulted in its guard page on the rig
# (docs/plans/breenfs-v2/rig-check-2.md).
REPLAY_LEAF = ("kernel::fs::breenfs::vfs::MountState$LT$W$GT$::replay_failed::",)
# Recursions whose depth the format bounds, and how many frames of each one
# path may hold (#3634 review: the walk counted the 848-byte
# visit_range_ordered::walk frame once, while a SPACE tree of several levels
# keeps one live per level). Each of these B-tree functions calls itself on
# a child node; Node::child (or the scrub's own child pointer) gives the
# child its parent's level minus one, and the node decode refuses a node
# whose level differs from its pointer's or reaches MAX_HEIGHT (btree.rs
# decode_node: 8). So a root at level 7 holds the most, eight frames.
# commit::fill_in descends the SPACE tree and, from a SPACE leaf's ROOT items,
# an FS tree, whose leaves it does not descend: two trees, sixteen frames.
# The walk cuts other cycles where they close, so check() refuses a
# BreenFS recursion this table does not name.
BTREE_MAX_HEIGHT = 8
RECURSION = {
    "kernel::fs::breenfs::btree::visit_range_ordered::walk::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::btree::Edit$LT$S$GT$::descend::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::btree::earlier_nodes::walk::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::btree::tree_nodes::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::btree::read_range_nodes::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::btree::range_nodes::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::scrub::Reader$LT$S$GT$::next::": BTREE_MAX_HEIGHT,
    "kernel::fs::breenfs::commit::fill_in::": 2 * BTREE_MAX_HEIGHT,
}
RECURSION_SCOPE = "kernel::fs::breenfs::"


def frame_size(disassembly, required=True):
    """Count AArch64 stack reservations from the LLVM function prologue."""
    size = 0
    for line in disassembly.splitlines():
        if match := re.search(r"\bsub\s+sp, sp, #(0x[0-9a-f]+|\d+)(, lsl #12)?", line):
            size += int(match[1], 0) << (12 if match[2] else 0)
        elif match := re.search(r"\bst[pr]\s+[^\[]+\[sp, #-(0x[0-9a-f]+|\d+)\]!", line):
            # A pre-indexed stp or str moves SP down before its store (#3687
            # review: str x30, [sp, #-0x50]! opened four frames on the boot path).
            size += int(match[1], 0)
        elif re.search(r"\b(?:bl|blr|ret)\s", line):
            break
    if required and not size:
        raise ValueError("expected a stack frame in the function prologue")
    return size


BOOT_ENTRY = "kernel_main"


def handoff_sp(disassembly, read_quad, entry):
    """The SP boot.S installs before it branches to `entry` (#3687 review).

    Walks .text.boot's disassembly in address order, tracking the x registers
    the handoff writes: a literal load (`read_quad` gives the 8 bytes at the
    literal's address), a move, an immediate and an add. A `bl` clobbers them
    and keeps SP, which the callee restores. Returns SP at the first `br` or
    `b` whose target is `entry`; raises if that SP is not known.
    """
    regs, sp = {}, None
    for line in disassembly.splitlines():
        match = re.match(r"^\s*[0-9a-f]+:\s+(\S+)\s*(.*?)\s*(?://.*)?$", line)
        if not match:
            continue
        op, args = match[1], [arg.strip() for arg in re.split(r",\s*", match[2])] if match[2] else []
        if op == "ldr" and len(args) == 2 and (m := re.match(r"(0x[0-9a-f]+)", args[1])) and args[0][0] == "x":
            regs[args[0]] = read_quad(int(m[1], 16))
        elif op == "mov" and len(args) == 2 and args[0] == "sp":
            sp = regs.get(args[1])
        elif op == "mov" and len(args) == 2 and args[1].startswith("#"):
            regs[args[0]] = int(args[1][1:], 0)
        elif op == "mov" and len(args) == 2:
            regs[args[0]] = regs.get(args[1])
        elif op == "add" and len(args) == 3 and args[0][0] == "x":
            left = regs.get(args[1])
            right = int(args[2][1:], 0) if args[2].startswith("#") else regs.get(args[2])
            regs[args[0]] = None if left is None or right is None else (left + right) & (1 << 64) - 1
        elif op == "bl":
            regs = {}
        elif op == "br" and regs.get(args[0]) == entry or op == "b" and args and args[0].startswith(hex(entry)):
            if sp is None:
                raise ValueError(f"the SP boot.S installs before {hex(entry)} is not a known value")
            return sp
        elif args and re.fullmatch(r"[xw]\d+", args[0]):
            regs.pop("x" + args[0][1:], None)
    raise ValueError(f"no branch to {hex(entry)} in .text.boot")


def handoff_stack(sp, stacks):
    """The (name, bottom, top) in `stacks` whose top `sp` is, or an error naming SP."""
    for name, bottom, top in stacks:
        if sp == top:
            return name, bottom, top
    raise ValueError(f"boot.S hands kernel_main SP {sp:#x}, the top of no known stack: "
                     + ", ".join(f"{name} {top:#x}" for name, _, top in stacks))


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


def heaviest_chain(graph, root, leaves, *, via=None, below=False):
    """The direct-call path from `root` to a leaf whose prologue frames sum highest.

    `leaves` lists the leaf and the callers it may be inlined into, deepest
    first; the first one with an out-of-line instance that `root` reaches is
    the leaf, and each of its reached generic instances ends the walk. An
    instance the root does not reach (another caller's monomorphization)
    does not stop the search, so a leaf inlined on this path falls back to
    the caller that holds its frame. `via` names a function the path must
    pass through first. With `below`, the leaf's own heaviest direct-call
    path, panics left out, is part of the sum, so the leaf instance is
    chosen after its callees are counted (#3634 review). Returns
    (total, [(frame, function), ...]). Only `bl` edges are followed: an
    indirect call on the path would hide its callee's frame from the sum.
    """
    prologues, _ = graph
    named_root = function_named(prologues, root)
    if named_root is None:
        raise ValueError(f"expected one function for {root}, got 0")
    stages = []
    if via is not None:
        if not (through := set(functions_named(prologues, via))):
            raise ValueError(f"{via} is not out of line")
        stages.append(through)
    present = [set(found) for name in leaves if (found := functions_named(prologues, name))]
    if not present:
        raise ValueError(f"none of {list(leaves)} is out of line")
    for leaf in present:
        if (path := heaviest_path(graph, named_root, stages + [leaf], below=below)) is not None:
            return path
    raise ValueError(f"no direct-call path from {named_root} to {sorted(set().union(*present))}")


def heaviest_below(graph, function):
    """The direct-call path below `function` (excluding it) whose prologue frames sum highest.

    Panic functions are left out. Returns (total, [(frame, function), ...]);
    (0, []) for a function with no direct callees.
    """
    total, chain = heaviest_path(graph, function, [{function}], below=True)
    return total - chain[0][0], chain[1:]


def recursion_limits(prologues, recursion=RECURSION):
    """How many frames of each function in `recursion` one path may hold."""
    limits = {}
    for name, depth in recursion.items():
        for function in functions_named(prologues, name):
            limits[function] = depth
    return limits


def heaviest_path(graph, root, stages, *, below=False, recursion=RECURSION):
    """The heaviest direct-call path from `root` through a function of each set in `stages`, in order.

    The path ends at its last stage's function, or with `below` continues to
    the heaviest path under it, panics left out. A function appears on one
    path once, or as many times as `recursion` allows for a recursion whose
    depth the source bounds; a call that would exceed that ends the branch.
    Results are reused only where the path above cannot change them: a
    function's sum depends on which functions of its own strongly connected
    component are already on the path, and that set is part of the cache
    key (#3634 review: a cache by function alone reused a sum cut short by
    another path's ancestors). Those that every way down from the function
    meets only past one that may not be called again are left out, because
    no walk from here gets to them. Returns (total, [(frame, function), ...]),
    or None when no path passes every stage.
    """
    prologues, calls = graph
    limits = recursion_limits(prologues, recursion)
    final = len(stages)
    frames = {}

    def frame(function):
        if function not in frames:
            frames[function] = frame_size("\n".join(prologues[function]), required=False)
        return frames[function]

    def enter(function, stage):
        while stage < final and function in stages[stage]:
            stage += 1
        return stage

    def steps(function, stage):
        if stage == final and not below:
            return []
        return [(callee, enter(callee, stage)) for callee in sorted(calls[function])
                if callee in prologues and (stage < final or "panic" not in callee)]

    # The states (function, stages passed) that reach the end of a path.
    start = (root, enter(root, 0))
    reached, callers, todo = {start}, {}, [start]
    while todo:
        state = todo.pop()
        for step in steps(*state):
            callers.setdefault(step, []).append(state)
            if step not in reached:
                reached.add(step)
                todo.append(step)
    useful = {state for state in reached if state[1] == final}
    todo = list(useful)
    while todo:
        for caller in callers.get(todo.pop(), ()):
            if caller not in useful:
                useful.add(caller)
                todo.append(caller)
    if start not in useful:
        return None
    edges = {}
    for function, stage in useful:
        edges.setdefault(function, set()).update(
            callee for callee, next_stage in steps(function, stage) if (callee, next_stage) in useful)
    component = strongly_connected(edges)

    sys.setrecursionlimit(max(sys.getrecursionlimit(), 20000))
    best, live = {}, {root: 1}
    # A cycle never leaves its component.
    inside = {function: [callee for callee in callees if component[callee] == component[function]]
              for function, callees in edges.items()}

    def met(function):
        """The functions on the path that a walk below `function` can meet, with their counts."""
        found, seen, todo = set(), {function}, [function]
        while todo:
            for callee in inside[todo.pop()]:
                count = live.get(callee, 0)
                if count:
                    found.add((callee, count))
                if callee not in seen and count < limits.get(callee, 1):
                    seen.add(callee)
                    todo.append(callee)
        return frozenset(found)

    def walk(function, stage):
        key = (function, stage, met(function))
        if key in best:
            return best[key]
        if len(best) > 2_000_000:
            raise ValueError(f"path-aware walk from {root} exceeded 2,000,000 states")
        heaviest = None
        for callee, next_stage in steps(function, stage):
            if (callee, next_stage) not in useful or live.get(callee, 0) >= limits.get(callee, 1):
                continue
            live[callee] = live.get(callee, 0) + 1
            found = walk(callee, next_stage)
            live[callee] -= 1
            if found is not None and (heaviest is None or found[0] > heaviest[0]):
                heaviest = found
        if heaviest is None and stage < final:
            result = None
        else:
            total, chain = heaviest or (0, [])
            result = (frame(function) + total, [(frame(function), function)] + chain)
        best[key] = result
        return result

    return walk(*start)


def strongly_connected(edges):
    """Each function's strongly connected component number in `edges` (iterative Tarjan)."""
    index, low, component, stack, on_stack = {}, {}, {}, [], set()
    counter = 0
    for root in sorted(edges):
        if root in index:
            continue
        work = [(root, iter(sorted(edges.get(root, ()))))]
        index[root] = low[root] = counter
        counter += 1
        stack.append(root)
        on_stack.add(root)
        while work:
            function, callees = work[-1]
            for callee in callees:
                if callee not in index:
                    index[callee] = low[callee] = counter
                    counter += 1
                    stack.append(callee)
                    on_stack.add(callee)
                    work.append((callee, iter(sorted(edges.get(callee, ())))))
                    break
                if callee in on_stack:
                    low[function] = min(low[function], index[callee])
            else:
                work.pop()
                if work:
                    low[work[-1][0]] = min(low[work[-1][0]], low[function])
                if low[function] == index[function]:
                    while True:
                        member = stack.pop()
                        on_stack.discard(member)
                        component[member] = index[function]
                        if member == function:
                            break
    return component


def undeclared_recursion(graph, scope=RECURSION_SCOPE, recursion=RECURSION):
    """Functions under `scope` that call themselves, directly or through a cycle, without a `recursion` entry."""
    prologues, calls = graph
    edges = {function: {callee for callee in calls[function] if callee in prologues} for function in prologues}
    component = strongly_connected(edges)
    sizes = {}
    for number in component.values():
        sizes[number] = sizes.get(number, 0) + 1
    declared = recursion_limits(prologues, recursion)
    return sorted(function for function in prologues
                  if function.startswith(scope) and function not in declared
                  and (function in edges[function] or sizes[component[function]] > 1))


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
    if undeclared := undeclared_recursion(graph):
        raise SystemExit("BreenFS recursion without a depth bound in RECURSION:\n"
                         + "\n".join(f"  {function}" for function in undeclared))

    over = []

    def budget(name, stack_size, root, leaves, reserve, *, via=None, min_free=0):
        total, chain = heaviest_chain(graph, root, leaves, via=via, below=True)
        used = total + reserve
        free = stack_size - used
        report = (f"{name}: {used} bytes of {stack_size} used, {free} bytes free "
                  f"(minimum {min_free}; reserve {reserve}) "
                  f"(frames: {[size for size, _ in chain]})")
        if free < min_free:
            over.append(report + "\n" + "\n".join(f"  {size:6} {name}" for size, name in chain))
        print(report)

    if path in ("both", "boot"):
        # #3685: kernel_main runs on per-CPU slot 0's idle/exception half
        # (linker.ld __boot_thread_stack_*). A kernel linked before that ran
        # it on the 64 KiB .bss.boot stack, at its high alias. The budget is
        # the stack whose top boot.S really loads into SP before it branches
        # to kernel_main, read from the code and its literal, not the
        # stack whose symbols exist (#3687 review: a handoff patched back to
        # the old stack passed with both new symbols in place).
        boot_bytes = {}
        for line in dump("-s", "--section=.text.boot").splitlines():
            if match := re.match(r"^ ([0-9a-f]+) ((?:[0-9a-f]{2,8} ?){1,4})", line):
                data = bytes.fromhex(match[2].replace(" ", ""))
                boot_bytes.update((int(match[1], 16) + i, byte) for i, byte in enumerate(data))

        def read_quad(at):
            return int.from_bytes(bytes(boot_bytes[at + i] for i in range(8)), "little")

        virt_base = next(int(line.split()[0], 16) for line in symbols if line.endswith(" KERNEL_VIRT_BASE"))
        stacks = []
        if any(line.endswith("__boot_thread_stack_top") for line in symbols):
            stacks.append(("__boot_thread_stack", address("__boot_thread_stack_bottom"),
                           address("__boot_thread_stack_top")))
        low = (address("__boot_stack_bottom"), address("__boot_stack_top"))
        stacks.append(("__boot_stack (high alias)", low[0] + virt_base, low[1] + virt_base))
        stacks.append(("__boot_stack", *low))
        sp = handoff_sp(dump("--disassemble", "--no-show-raw-insn", "--section=.text.boot"), read_quad,
                        address(" kernel_main"))
        stack_name, bottom, top = handoff_stack(sp, stacks)
        boot_size = top - bottom
        print(f"boot.S hands kernel_main SP {sp:#x}: {stack_name}, {boot_size} bytes")
        # The whole boot thread, not one leaf: the deepest direct-call path
        # below kernel_main must fit too. At 326974eca that path (the BreenFS
        # mount's journal replay) was about 80 KB, past the 64 KiB stack,
        # whose bottom sits just above ttbr1_l2_ram (#3685).
        named_root = function_named(graph[0], BOOT_ROOT)
        total, chain = heaviest_path(graph, named_root, [{named_root}], below=True)
        used = total + BOOT_RESERVE
        report = (f"kernel_main boot thread: {used} bytes of {boot_size} used, "
                  f"{boot_size - used} bytes free (reserve {BOOT_RESERVE}) "
                  f"(frames: {[size for size, _ in chain]})")
        if used > boot_size:
            over.append(report + "\n" + "\n".join(f"  {size:6} {name}" for size, name in chain))
        print(report)
        budget("early BreenFS recovery", boot_size, BOOT_ROOT, BOOT_LEAF, BOOT_RESERVE)
        budget("early BreenFS single-root recovery", boot_size, BOOT_ROOT, SINGLE_ROOT_LEAF, BOOT_RESERVE)
        budget("early BreenFS orphan preparation", boot_size, BOOT_ROOT, PREPARE_LEAF, BOOT_RESERVE)
        budget("early BreenFS multi-ROOT orphan write", boot_size, BOOT_ROOT, ORPHAN_WRITE_LEAF,
               BOOT_RESERVE, via=ORPHAN_RECOVERY)
    if path in ("both", "publication"):
        for name, leaf in (("BreenFS publication freeze", PUBLICATION_LEAF),
                           ("BreenFS publication preparation", PREPARE_LEAF),
                           ("BreenFS off-lock replay", REPLAY_LEAF)):
            budget(name, 128 * 1024, PUBLICATION_ROOT, leaf, PUBLICATION_RESERVE, min_free=PUBLICATION_MIN_FREE)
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
