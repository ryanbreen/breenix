#!/usr/bin/env python3
"""The boot stack check's leaf follows the root's path (issue #3627).

At main 45e2dd5f9 the multi-ROOT orphan write's leaf, write_direct, had an
out-of-line instance only for another caller; this root's instance was
inlined into write_prepared. The check took the unreachable instance as the
leaf and failed with no direct-call path.
"""

import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "arm64_breenfs_boot_stack_test", Path(__file__).with_name("arm64_breenfs_boot_stack_test.py"))
STACK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(STACK)

LEAF = "kernel::fs::breenfs::commit::PreparedCommit::write_direct::"
ROOT = "kernel::fs::breenfs::recover::reclaim_orphans::"
CALLER = "kernel::fs::breenfs::commit::Committer::write_prepared::"


def prologue(frame):
    return [f"0: \tstp\tx29, x30, [sp, #-{frame}]!", "4: \tret"]


class LeafSelection(unittest.TestCase):
    def graph(self, root_reaches_leaf):
        root = ROOT + "h01"
        caller = CALLER + "h02"
        leaf = LEAF + "h03"
        other = "kernel::fs::breenfs::recovery_service::prepare::h04"
        prologues = {root: prologue(64), caller: prologue(7088), leaf: prologue(128), other: prologue(32)}
        calls = {root: {caller}, caller: {leaf} if root_reaches_leaf else set(), leaf: set(), other: {leaf}}
        return (prologues, calls), root

    def test_an_unreached_leaf_instance_falls_back_to_the_inlining_caller(self):
        graph, root = self.graph(root_reaches_leaf=False)
        total, chain = STACK.heaviest_chain(graph, ROOT, (LEAF, CALLER))
        self.assertEqual((total, [name for _, name in chain]), (64 + 7088, [root, CALLER + "h02"]))

    def test_a_reached_leaf_instance_stays_the_leaf(self):
        graph, root = self.graph(root_reaches_leaf=True)
        total, chain = STACK.heaviest_chain(graph, ROOT, (LEAF, CALLER))
        self.assertEqual(total, 64 + 7088 + 128)
        self.assertEqual(chain[-1][1], LEAF + "h03")

    def test_no_path_to_any_leaf_is_still_refused(self):
        graph, root = self.graph(root_reaches_leaf=False)
        prologues, calls = graph
        calls[root] = set()
        with self.assertRaisesRegex(ValueError, "no direct-call path"):
            STACK.heaviest_chain((prologues, calls), ROOT, (LEAF, CALLER))


class BelowTheLeaf(unittest.TestCase):
    """#3631 review: write_prepared calls Superblock::encode directly, a
    4,144-byte frame live under the leaf's, which the walk stopped before."""

    def test_the_heaviest_direct_chain_below_the_leaf_is_counted(self):
        leaf = CALLER + "h02"
        encode = "kernel::fs::breenfs::format::Superblock::encode::h05"
        crc = "kernel::fs::breenfs::crc32c::checksum::h06"
        small = "kernel::fs::breenfs::commit::fill::h07"
        panic = "core::panicking::panic_fmt::h08"
        prologues = {leaf: prologue(7088), encode: prologue(4144), crc: prologue(48),
                     small: prologue(1280), panic: prologue(9000)}
        # A cycle back to the leaf ends that branch; a panic is left out.
        calls = {leaf: {encode, small, panic}, encode: {crc, leaf}, crc: set(), small: set(), panic: set()}
        total, chain = STACK.heaviest_below((prologues, calls), leaf)
        self.assertEqual((total, [name for _, name in chain]), (4144 + 48, [encode, crc]))

    def test_a_leaf_without_callees_adds_nothing(self):
        leaf = CALLER + "h02"
        self.assertEqual(STACK.heaviest_below(({leaf: prologue(7088)}, {leaf: set()}), leaf), (0, []))


class PathAware(unittest.TestCase):
    """#3634 review: the walk cached a function's sum after cutting calls
    back to its ancestors, reused it under other ancestors, and chose the
    leaf before counting the frames below it."""

    def test_a_sum_cut_by_one_path_is_not_reused_on_another(self):
        # The old cache returned 80 (b, then a without its call back to b):
        # a's sum, cut because b was its ancestor, missed b -> a -> tail.
        leaf, a, b, tail = (CALLER + "h02", "fixture::a::h11", "fixture::b::h12", "fixture::tail::h13")
        prologues = {leaf: prologue(7088), a: prologue(16), b: prologue(32), tail: prologue(64)}
        calls = {leaf: {a, b}, a: {b, tail}, b: {a}, tail: set()}
        total, chain = STACK.heaviest_below((prologues, calls), leaf)
        self.assertEqual((total, [name for _, name in chain]), (112, [b, a, tail]))

    def test_the_leaf_instance_is_chosen_after_its_callees(self):
        root = ROOT + "h01"
        heavy, light = LEAF + "h03", LEAF + "h04"
        callee = "fixture::encode::h14"
        prologues = {root: prologue(16), heavy: prologue(160), light: prologue(144), callee: prologue(128)}
        calls = {root: {heavy, light}, heavy: set(), light: {callee}, callee: set()}
        total, chain = STACK.heaviest_chain((prologues, calls), ROOT, (LEAF,), below=True)
        self.assertEqual((total, [name for _, name in chain]), (16 + 144 + 128, [root, light, callee]))


class BoundedRecursion(unittest.TestCase):
    WALK = "kernel::fs::breenfs::btree::visit_range_ordered::walk::h15"

    def test_a_declared_recursion_holds_one_frame_per_level(self):
        leaf, read = CALLER + "h02", "fixture::read_node::h16"
        prologues = {leaf: prologue(64), self.WALK: prologue(208), read: prologue(400)}
        calls = {leaf: {self.WALK}, self.WALK: {self.WALK, read}, read: set()}
        total, chain = STACK.heaviest_below((prologues, calls), leaf)
        self.assertEqual(total, STACK.BTREE_MAX_HEIGHT * 208 + 400)
        self.assertEqual([name for _, name in chain], [self.WALK] * STACK.BTREE_MAX_HEIGHT + [read])

    def test_an_undeclared_recursion_is_refused(self):
        undeclared = "kernel::fs::breenfs::btree::new_walk::h17"
        cycle = ("kernel::fs::breenfs::ops::ping::h18", "kernel::fs::breenfs::ops::pong::h19")
        outside = "kernel::memory::kva_extent::split::h20"
        prologues = {name: prologue(16) for name in (self.WALK, undeclared, *cycle, outside)}
        calls = {self.WALK: {self.WALK}, undeclared: {undeclared}, cycle[0]: {cycle[1]}, cycle[1]: {cycle[0]},
                 outside: {outside}}
        self.assertEqual(STACK.undeclared_recursion((prologues, calls)), sorted([undeclared, *cycle]))


class BootHandoff(unittest.TestCase):
    """#3687 review: the budget followed the linker symbols, so a boot.S that
    handed kernel_main the old 64 KiB stack still passed, and frame_size()
    skipped a pre-indexed str that moves SP."""

    KERNEL_MAIN = 0xFFFF000040601000
    VIRT = 0xFFFF000000000000
    STACKS = [("__boot_thread_stack", 0xFFFF000043100020, 0xFFFF000043200000),
              ("__boot_stack (high alias)", VIRT + 0x40406070, VIRT + 0x40416070),
              ("__boot_stack", 0x40406070, 0x40416070)]
    LITERALS = {0x40200500: 0x40416070, 0x40200508: VIRT, 0x40200510: 0xFFFF000043200000,
                0x40200520: KERNEL_MAIN}

    def handoff(self, *body):
        lines = ["402000a4: \tldr\tx0, 0x40200500 <secondary_hang+0x1c>",
                 "402000a8: \tmov\tsp, x0",
                 "402000dc: \tbl\t0x40200108 <setup_mmu>",
                 *body,
                 "402000f4: \tldr\tx1, 0x40200520 <secondary_hang+0x3c>",
                 "402000f8: \tmov\tx0, #0x0                // =0",
                 "402000fc: \tbr\tx1"]
        sp = STACK.handoff_sp("\n".join(lines), self.LITERALS.__getitem__, self.KERNEL_MAIN)
        return STACK.handoff_stack(sp, self.STACKS)

    def test_the_per_cpu_stack_handoff_budgets_its_one_mebibyte(self):
        name, bottom, top = self.handoff("402000e0: \tldr\tx0, 0x40200510 <secondary_hang+0x2c>",
                                         "402000e4: \tmov\tsp, x0")
        self.assertEqual((name, top - bottom), ("__boot_thread_stack", 0x100000 - 32))

    def test_the_old_boot_stack_handoff_budgets_64_kib(self):
        name, bottom, top = self.handoff("402000e0: \tldr\tx0, 0x40200500 <secondary_hang+0x1c>",
                                         "402000e4: \tldr\tx1, 0x40200508 <secondary_hang+0x24>",
                                         "402000e8: \tadd\tx0, x0, x1",
                                         "402000ec: \tmov\tsp, x0")
        self.assertEqual((name, top - bottom), ("__boot_stack (high alias)", 64 * 1024))

    def test_a_handoff_to_no_known_stack_is_refused(self):
        with self.assertRaisesRegex(ValueError, "top of no known stack"):
            self.handoff("402000e0: \tldr\tx0, 0x40200508 <secondary_hang+0x24>", "402000e4: \tmov\tsp, x0")

    def test_an_sp_set_from_an_unknown_register_is_refused(self):
        with self.assertRaisesRegex(ValueError, "not a known value"):
            self.handoff("402000e0: \tmrs\tx0, SP_EL0", "402000e4: \tmov\tsp, x0")

    def test_a_pre_indexed_str_opens_a_frame(self):
        self.assertEqual(STACK.frame_size("0: \tstr\tx30, [sp, #-0x50]!\n4: \tbl\t0x10 <f>"), 0x50)
        self.assertEqual(STACK.frame_size("0: \tstr\tx30, [sp, #0x50]\n4: \tret", required=False), 0)


if __name__ == "__main__":
    unittest.main()
