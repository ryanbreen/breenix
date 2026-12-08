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


if __name__ == "__main__":
    unittest.main()
