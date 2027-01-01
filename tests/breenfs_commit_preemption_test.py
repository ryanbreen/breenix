#!/usr/bin/env python3
"""E24 coordinator ruling 488 corrects 51117672's counter prohibition.

The I/O entry count stays: waits park and release it, while CPU work reaches
an explicit point between bounded items. A work item is one scan entry, node,
data extent (at most 256 pages), deferred edit or device publication batch.
Node edits have format-bounded height/size; transaction-sized loops do not.
This census checks those loop boundaries, not elapsed time or guest affinity.
"""
import re
import unittest

from breenfs_mount_lock_test import (
    BREENFS, ROOT, block_end, function, strip_comments, guard_ranges, spin_locks,
)

# Fixed bound on pages in a dirty run / data extent between points.
MAX_WORK_ITEMS_PER_POINT = 256

# Transaction-sized loops on the worker's preparation/publication call tree.
# Each named function must contain a point; each listed loop must start with
# one, so continue/error paths cannot bypass the next scheduling opportunity.
LOOPS = {
    'vfs.rs': {
        'mapped_nodes': ('for entry in state.nodes.values()',),
        # drain_dirty's walk (DEV-312(3) moved it into drain_each).
        'drain_each': ('for &ino in &self.dirty_nodes',),
        # commit_generation_up_to runs each attempt here (0dc9c767f); the
        # attempt's finish_publication prepares N, and write_and_install
        # writes and installs it.
        'commit_generation_attempt': (),
        'finish_publication': (),
        'write_and_install': ('for ino in touched',
                              'for grant in core::mem::take(&mut frozen.grants)'),
        'abandon': ('for grant in frozen.grants',),
        # The refresh walk; the replay walk is replay_share's (E1-15b).
        'materialize': ('while steps < MATERIALIZE_STEPS',),
        'replay_share': ('while *steps < MATERIALIZE_STEPS',),
    },
    # Preparation stages runs in place (stage_runs_shared, which
    # write_runs_shared wraps); write_runs is that walk followed by a clear.
    'dirty.rs': {'stage_runs_shared': ('while let Some((&first, _)) = pages.next()',)},
    'txn.rs': {'settle_changes': ('loop',)},
    'commit.rs': {
        'wake': ('for waiter in &self.waiters',),
        # One live data extent (at most 256 blocks) per point.
        'prepare': ('for (start, length) in txn.live_data()',
                    'for (addr, len) in ranges'),
        # Nodes are staged a sector at a time; data goes straight to the
        # device in runs of at most RUN_BYTES (E3-10). write_cached runs
        # write_streamed with a new stream (DEV-312(3)).
        'write_streamed': ('for (ptr, bytes) in self.encoded_nodes()',
                           'for (i, bytes) in bytes.chunks_exact(sector).enumerate()',
                           'for run in bytes[staged * sector..].chunks(run_bytes)',
                           'for (&addr, bytes) in self.data.iter()'),
    },
    'ops.rs': {'prepare_commit_trimming': (), 'reclaim_orphans': ()},
    'recover.rs': {'scan_space': ('while let Some((ptr, limit, lower, upper)) = todo.pop()',)},
}


class CommitPreemption(unittest.TestCase):
    def assert_point_at_boundary(self, code, boundary):
        with self.subTest(boundary=boundary):
            pattern = rf'({boundary})\s*preemption_point\(\);'
            self.assertRegex(code, pattern)
            without_point = re.sub(pattern, r'\1', code, count=1)
            with self.assertRaises(AssertionError):
                self.assertRegex(without_point, pattern)

    def assert_point_at_each(self, code, boundary, count):
        """Each of `count` occurrences of `boundary` is followed by a point."""
        with self.subTest(boundary=boundary):
            self.assertEqual(len(re.findall(boundary, code)), count)
            self.assertEqual(len(re.findall(rf'({boundary})\s*preemption_point\(\);', code)), count)

    def test_prepare_preempts_for_each_staged_node(self):
        source = strip_comments((BREENFS / 'commit.rs').read_text())
        prepare = function(source, 'prepare')
        for iteration in (
            'for (&addr, node) in txn.writes()',
            'while let Some((_, node)) = nodes.first_key_value()',
        ):
            self.assert_point_at_boundary(prepare, re.escape(iteration) + r'\s*\{')
        # Sizing the node maps walks the transaction's writes once more.
        self.assertIn('txn.writes().inspect(|_| preemption_point()).count()', prepare)

    def test_fill_preempts_for_each_decoded_child_and_leaf_item(self):
        source = strip_comments((BREENFS / 'commit.rs').read_text())
        # fill wraps fill_in, the recursion (one frame per level).
        self.assertIn('fill_in(ptr, pending, done, visiting, generation, uuid, &mut failed)',
                      function(source, 'fill'))
        fill = function(source, 'fill_in')
        # The recursive call starts with a point before the early returns
        # for already-filled and unmodified children.
        self.assertRegex(
            fill,
            r'\bfor entry in &mut node\.children\s*\{\s*'
            r'let child = BlockPtr\s*\{[^{}]*\};\s*entry\.child_csum = fill_in\(child,',
        )
        self.assert_point_at_boundary(fill, r'^\{')
        self.assert_point_at_boundary(
            fill, re.escape('for i in 0..node.items.len()') + r'\s*\{',
        )

    def test_space_range_preempts_while_walking_and_collecting_items(self):
        space = strip_comments((BREENFS / 'space.rs').read_text())
        btree = strip_comments((BREENFS / 'btree.rs').read_text())
        promotion = function(space, 'promote')
        # Promotion walks PENDING twice: once to check, once to fill FREE's copy.
        self.assert_point_at_each(promotion,
            re.escape('btree::visit_range(base, root, pending_key(0), pending_key(u64::MAX), &mut |key, bytes|') + r'\s*\{',
            2)
        self.assert_point_at_boundary(promotion,
            re.escape('for (&start, &length) in &released.runs') + r'\s*\{')
        # The free function, not Value::range.
        free_range = btree[re.search(r'\bpub fn range<', btree).start():]
        self.assertIn('range_limit(store, root, lower, upper, usize::MAX)', function(free_range, 'range'))
        self.assertIn(
            'visit_range_ordered(store, root, lower, upper, false, visit)',
            function(btree, 'visit_range'),
        )
        self.assert_point_at_boundary(
            function(btree, 'range_limit'),
            re.escape('visit_range(store, root, lower, upper, &mut |key, bytes|') + r'\s*\{',
        )
        ordered = function(btree, 'visit_range_ordered')
        self.assertIn('walk(store, node, bound, lower, upper, reverse, visit, &mut failed);', ordered)
        walk = function(ordered, 'walk')
        self.assert_point_at_boundary(walk, r'^\{')
        self.assert_point_at_boundary(walk, re.escape('for step in 0..end.saturating_sub(start)') + r'\s*\{')
        self.assertIn('return leaf(store, &node, lower, upper, reverse, visit, failed);', walk)
        self.assert_point_at_boundary(function(ordered, 'leaf'), re.escape('for step in 0..end - start') + r'\s*\{')

    def test_service_mappings_preempts_before_each_mapping(self):
        source = strip_comments((BREENFS / 'vfs.rs').read_text())
        service = function(source, 'service_mappings')
        # Check both the handle walk and the post-publication receipt walk.
        # The point must run before upgrade can skip a dead handle.
        for iterable in (r'handles\.iter\(\)\.enumerate\(\)', r'staged'):
            with self.subTest(iterable=iterable):
                head = rf'\bfor\s+[^{{}}\n]+?\s+in\s+{iterable}\s*\{{'
                point = f'({head})' + r'\s*preemption_point\(\);'
                self.assertRegex(service, point)
                no_point = re.sub(point, r'\1', service, count=1)
                with self.assertRaises(AssertionError):
                    self.assertRegex(no_point, point)

    def test_cpu_work_reaches_bounded_points(self):
        for file, functions in LOOPS.items():
            source = strip_comments((BREENFS / file).read_text())
            for name, loops in functions.items():
                with self.subTest(file=file, function=name):
                    code = function(source, name)
                    self.assertIn('preemption_point();', code)
                    for loop in loops:
                        pattern = re.escape(loop) + r'\s*\{\s*preemption_point\(\);'
                        self.assertRegex(code, pattern)
                        code = re.sub(pattern, '', code, count=1)
        txn = strip_comments((BREENFS / 'txn.rs').read_text())
        self.assertIn('self.settle_changes()', function(txn, 'settle'))
        ops = strip_comments((BREENFS / 'ops.rs').read_text())
        # One orphan map with flags: each entry, with or without work, is one
        # scan item between points.
        self.assert_point_at_boundary(function(ops, 'reclaim_orphans'),
            re.escape('while let Some((&ino, &Orphan { work, service, deferred, large, .. })) = self.orphans.range(cursor..).next() {')
            + r'\s*' + re.escape('cursor = ino.checked_add(1).ok_or(Error::EIO)?;'))
        dirty = strip_comments((BREENFS / 'dirty.rs').read_text())
        self.assertIn(f'const RUN_PAGES: u64 = {MAX_WORK_ITEMS_PER_POINT};', dirty)
        self.assertIn('.min(RUN_PAGES) as usize', function(dirty, 'stage_runs_shared'))
        commit = strip_comments((BREENFS / 'commit.rs').read_text())
        self.assertNotIn('txn.writes().clone()', function(commit, 'prepare'))
        vfs = strip_comments((BREENFS / 'vfs.rs').read_text())
        retain_open = function(vfs, 'retain_open')
        loop = re.search(r'\bfor _ in 0\.\.RETAIN_OPEN_STEPS\s*\{', retain_open)
        self.assertIsNotNone(loop)
        end = block_end(retain_open, loop.end())
        self.assert_point_at_boundary(
            retain_open[loop.end():end],
            re.escape('let Some(times) = batch.next() else { break; };'),
        )
        self.assertIn('preemption_point();', function(vfs, 'commit_due'))
        self.assertIn('preemption_point();', function(vfs, 'apply_touches'))
        # Points and calls into the instrumented core must not be under a
        # BreenFS spin lock (sleeping MountLock exclusion may remain held).
        for path in BREENFS.glob('*.rs'):
            source = strip_comments(path.read_text())
            for lock, line, held in guard_ranges(source, spin_locks(source)):
                self.assertNotIn('preemption_point(', held, f'{path}:{line} {lock}')
        # Require the batch point after submit/wait returned, outside the
        # device ownership in the driver request gate and cache operation.
        self.assertRegex(function(commit, 'write_streamed'),
                         r'cache\.submit\(device, group\)\.wait\(\)\.map_err\([^;]+;\s*preemption_point\(\);')

    def test_waits_park_with_the_count_released(self):
        # E2.2: the BreenFS waits and AHCI admission park through the park
        # contract (task::park), which releases exactly the caller's baseline
        # for the switch and takes it back.
        mount = strip_comments((BREENFS / 'mount_lock.rs').read_text())
        self.assertIn('self.inner.lock_interruptible()', function(mount, 'lock_interruptible'))
        for path, name in [(ROOT / 'kernel/src/sync/sleep_lock.rs', 'park'),
                           (BREENFS / 'commit_signal.rs', 'wait')]:
            code = function(strip_comments(path.read_text()), name)
            self.assertIn('park::wait(', code)
            self.assertNotRegex(code, r'\bpreempt_(?:enable|disable)\(')
        waitqueue = (ROOT / 'kernel/src/task/waitqueue.rs').read_text()
        source = strip_comments(waitqueue)
        # ARM64 enters through a naked stub that hands the caller's return
        # address to the sleep, so the lockup capture names the wait site.
        self.assertIn('naked_asm!("mov x0, x30", "b {}", sym sleep_from);', waitqueue)
        self.assertIn('sleep_while_blocked(return_pc);', function(source, 'sleep_from'))
        non_arm_entry = re.search(r'\bpub\s+fn\s+schedule_current_wait\s*\(\)\s*\{', source)
        self.assertIsNotNone(non_arm_entry)
        self.assertIn('sleep_while_blocked();', function(source[non_arm_entry.start():], 'schedule_current_wait'))
        wait = function(source, 'sleep_while_blocked')
        # The level the caller holds is released for the sleep and taken back
        # after it (task::park::release_for_sleep releases one only when one
        # is held, so a caller at level 0 keeps its depth).
        release = re.escape('let released = super::park::release_for_sleep();')
        switch = re.escape('switch_while_blocked();')
        retake = re.escape('super::park::retake_after_sleep(released);')
        park = strip_comments((ROOT / 'kernel/src/task/park_sleep_release.rs').read_text())
        self.assertRegex(function(park, 'release_for_sleep'),
                         re.escape('let held = depth() != 0;') + r'\s*' + re.escape('if held {') + r'\s*'
                         + re.escape('crate::per_cpu::preemption_release();'))
        self.assertRegex(function(park, 'retake_after_sleep'),
                         re.escape('if released.0 {') + r'\s*' + re.escape('crate::per_cpu::preemption_hold();'))
        # The park's own switch is the same loop, entered with the levels
        # already released (park_core::commit_loop releases, sleeps, retakes).
        self.assertIn('switch_while_blocked();', function(source, 'sleep_released'))
        core = strip_comments((ROOT / 'kernel/src/task/park_core.rs').read_text())
        self.assertRegex(function(core, 'commit_loop'),
                         re.escape('entry.release_for_sleep(hooks);') + r'\s*' + re.escape('hooks.sleep();')
                         + r'\s*' + re.escape('entry.retake_after_sleep(hooks);'))
        # ARM64 switches through the native scheduler, with no reclamation
        # while the blocked state is published; x86 halts.
        parks = (
            ('target_arch = "aarch64"',
             re.escape('crate::arch_impl::aarch64::context_switch::schedule_from_kernel();')),
            ('not(target_arch = "aarch64")', re.escape('halt_blocked_current();')),
        )
        switching = function(source, 'switch_while_blocked')

        def assert_park_releases_count(code):
            self.assertRegex(code, release + r'\s*' + switch + r'\s*' + retake)

        def assert_switch_keeps_count(code):
            loop = re.search(r'\bloop\s*\{', code)
            self.assertIsNotNone(loop)
            end = block_end(code, loop.end())
            for cfg, arm in parks:
                prefix = re.escape(strip_comments(f'#[cfg({cfg})]')) + r'\s*'
                self.assertRegex(code[loop.end():end], prefix + arm)
            self.assertNotRegex(code, r'\bpreempt_(?:enable|disable)\(')
            self.assertNotIn('run_deferred_reclamation', code)

        assert_park_releases_count(wait)
        assert_switch_keeps_count(switching)
        with self.assertRaises(AssertionError):
            assert_park_releases_count(re.sub(release, '', wait, count=1))
        with self.assertRaises(AssertionError):
            assert_switch_keeps_count(switching.replace('halt_blocked_current();', 'crate::per_cpu::preemption_release();'))
        # Ruling 488 retains the driver's existing sleepable entry contract.
        ahci = (ROOT / 'kernel/src/drivers/ahci/mod.rs').read_text()
        self.assertIn('park::wait(', function(strip_comments(ahci), 'park_for_port'))
        completion = (ROOT / 'kernel/src/task/completion.rs').read_text()
        self.assertIn('crate::task::park::release_baseline()', completion)
        self.assertIn('crate::task::park::retake_baseline(released)', completion)
        self.assertIn('schedule_from_kernel()', completion)
        mmio = (ROOT / 'kernel/src/drivers/virtio/block_mmio.rs').read_text()
        self.assertIn('park::wait(', function(strip_comments(mmio), 'wait_for_slot'))


if __name__ == '__main__':
    unittest.main()
