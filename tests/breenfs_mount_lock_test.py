#!/usr/bin/env python3
"""C1 (E24 coordinator ledger 309, issue #3033): no spin lock in breenfs is
held across a block read.

ext2's #728 showed the failure: a spin-lock holder sleeps on block I/O while
contenders spin with preemption disabled (x86 syscalls also run with
interrupts masked), so the holder's completion can be denied every CPU. That
livelock needs the kernel scheduler, so this host check is a structural
census, as ledger 309 permits, in the style of tests/ext2_lock_structure.rs.

Census: every spin::Mutex or spin::RwLock declared in kernel/src/fs/breenfs/
(a struct field or a static) is found, each of its acquisitions is located,
and the guard's live range is derived from the source (a let-bound guard
lives to its drop() or the end of its block; a temporary lives to the end of
its statement, including a for/if/match body). No live range may contain a
call that reaches the buffer cache or a device read. Spin locks declared
outside fs/breenfs (for example VNode fields) and guards a function returns
to its caller are not followed by this census.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
BREENFS = ROOT / 'kernel/src/fs/breenfs'

# Calls that read nodes or data through the buffer cache or a device, or that
# wait. Files methods read the node store; the MountState helpers below read
# inodes through it.
IO_CALLS = (
    'files.', 'read_verified(', 'read_block(', 'read_blocks(', 'self.get(',
    'recover::recover(', 'recover(', '.inode(', '.attrs(', '.regular(',
    '.directory(', 'drain_dirty(', 'drain_pages(', 'prepare_files(',
    'write_cached(', 'open_locked(', 'apply_touches(', 'commit_generation(',
    'sync_generation(', 'commit_due(', 'sync_range(', '.wait(',
)


def strip_comments(source):
    """Blank comments and string/char literals, keeping offsets."""
    out = list(source)
    i, n = 0, len(source)
    while i < n:
        if source.startswith('//', i):
            j = source.find('\n', i)
            j = n if j < 0 else j
            out[i:j] = ' ' * (j - i)
            i = j
        elif source.startswith('/*', i):
            j = source.find('*/', i + 2)
            j = n if j < 0 else j + 2
            out[i:j] = [c if c == '\n' else ' ' for c in source[i:j]]
            i = j
        elif source[i] == '"':
            j = i + 1
            while j < n and source[j] != '"':
                j += 2 if source[j] == '\\' else 1
            out[i + 1:j] = ' ' * (j - i - 1)
            i = j + 1
        elif source[i] == "'" and re.match(r"'(\\.|[^\\'])'", source[i:i + 4]):
            j = source.index("'", i + 1 + (source[i + 1] == '\\'))
            out[i + 1:j] = ' ' * (j - i - 1)
            i = j + 1
        else:
            i += 1
    return ''.join(out)


def spin_locks(source):
    """Names of fields and statics whose type is a spin lock."""
    imported = set()
    for group in re.findall(r'use\s+spin::\{([^}]*)\}', source):
        imported |= {name.strip() for name in group.split(',')}
    imported |= set(re.findall(r'use\s+spin::(\w+)\s*;', source))
    kinds = {name for name in imported if name in ('Mutex', 'RwLock')}
    spellings = [rf'spin::{kind}' for kind in ('Mutex', 'RwLock')] + sorted(kinds)
    names = set()
    for spelling in spellings:
        names |= set(re.findall(rf'\b(\w+)\s*:\s*{re.escape(spelling)}\s*<', source))
    return names


def statement_end(code, start):
    """End of the statement containing `start` (a ';' at depth 0, or the
    close of the enclosing block)."""
    depth = 0
    i = start
    while i < len(code):
        c = code[i]
        if c in '([{':
            depth += 1
        elif c in ')]}':
            if depth == 0:
                return i
            depth -= 1
            if depth == 0 and c == '}':
                # A block-bodied statement (for/if/match/while) ends at its
                # brace unless an else/chain continues it.
                rest = code[i + 1:].lstrip()
                if not rest.startswith(('else', '.', '?', ';', ')')):
                    return i + 1
        elif c == ';' and depth == 0:
            return i
        i += 1
    return i


def block_end(code, start):
    depth = 0
    for i in range(start, len(code)):
        if code[i] in '([{':
            depth += 1
        elif code[i] in ')]}':
            if depth == 0:
                return i
            depth -= 1
    return len(code)


def guard_ranges(code, names):
    """(name, line, live-range text) for each acquisition of a named lock."""
    ranges = []
    pattern = re.compile(r'\b(' + '|'.join(map(re.escape, sorted(names))) +
                         r')\s*\.\s*(lock|read|write|upgradeable_read)\s*\(\s*\)')
    for match in pattern.finditer(code) if names else ():
        start = match.end()
        line = code.count('\n', 0, match.start()) + 1
        head = max(code.rfind(c, 0, match.start()) for c in ';{}') + 1
        end = statement_end(code, head)
        binding = re.fullmatch(r'\s*let\s+(?:mut\s+)?(\w+)\s*(?::[^=]*)?=\s*[\w.&*\s]*',
                               code[head:match.start()])
        if binding and re.fullmatch(r'[\s?]*', code[start:end]):
            # A let-bound guard lives to its drop() or the end of its block.
            guard = binding.group(1)
            close = block_end(code, start)
            dropped = re.search(rf'\bdrop\(\s*{guard}\s*\)', code[start:close])
            text = code[start:start + dropped.start() if dropped else close]
        else:
            # A temporary lives to the end of its whole statement.
            text = code[head:end]
        ranges.append((match.group(1), line, text))
    return ranges


def violations(source, path='<source>'):
    code = strip_comments(source)
    found = []
    for name, line, text in guard_ranges(code, spin_locks(code)):
        text = re.sub(r'\s+', '', text)
        calls = sorted({call for call in IO_CALLS if call.replace(' ', '') in text})
        if calls:
            found.append(f'{path}:{line}: spin lock `{name}` held across {", ".join(calls)}')
    return found


def census():
    found, acquisitions = [], 0
    for path in sorted(BREENFS.glob('*.rs')):
        source = path.read_text()
        code = strip_comments(source)
        acquisitions += len(guard_ranges(code, spin_locks(code)))
        found += violations(source, path.relative_to(ROOT))
    return found, acquisitions


class MountLockCensus(unittest.TestCase):
    def test_no_spin_guard_spans_a_block_read(self):
        found, acquisitions = census()
        # WRITABLE_OWNERS (vfs.rs) and the decoded-node index (node_cache.rs)
        # are spin locks with short sections; fewer than three acquisitions
        # means the scanner stopped seeing the tree.
        self.assertGreaterEqual(acquisitions, 3, 'census found no spin-lock acquisitions')
        self.assertEqual(found, [], '\n'.join(found))

    def test_scanner_reddens_on_a_guard_held_across_a_read(self):
        held = '''use spin::{Mutex, MutexGuard};
struct Mount { state: Mutex<State> }
impl Mount {
    fn read(&self) { let mut state = self.state.lock(); state.files.read(1); }
    fn tail(&self) -> u64 { self.state.lock().inode(2) }
    fn each(&self) { for n in self.state.lock().nodes.iter() { n.files.read(3); } }
}'''
        self.assertEqual(len(violations(held)), 3, violations(held))

    def test_scanner_accepts_sections_that_end_before_io(self):
        scoped = '''use spin::Mutex;
static OWNERS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
struct Store { decoded: Mutex<Vec<u64>> }
impl Store {
    fn get(&self) {
        { let cache = self.decoded.lock(); cache.len(); }
        let node = self.get(1);
        let guard = OWNERS.lock();
        drop(guard);
        files.read(2);
        let n = self.decoded.lock().len();
    }
}'''
        self.assertEqual(violations(scoped), [])


def function(code, name):
    start = re.search(rf'\bfn\s+{name}\b', code)
    assert start, f'fn {name} missing'
    opening = code.index('{', start.end())
    return code[opening:block_end(code, opening + 1) + 1]


def kernel_arm(code, name):
    """The body of the cfg(not(test)) definition of fn `name`."""
    for match in re.finditer(rf'#\[cfg\(not\(test\)\)\]\s*(?:pub\s+)?fn\s+{name}\b', code):
        return function(code[match.start():], name)
    raise AssertionError(f'kernel fn {name} missing')


class MountLockMechanism(unittest.TestCase):
    """The exclusion C1's fix put on Mount.state, pinned as ext2's #728
    guard pins its park path."""

    def setUp(self):
        self.raw_lock = (BREENFS / 'mount_lock.rs').read_text()
        self.lock = strip_comments(self.raw_lock)
        # Since E2.6a the exclusion is sync::SleepLock, the same mechanism
        # moved out of mount_lock.rs (docs/plans/e2-sleepable-contexts.md §8).
        self.sleep = strip_comments((ROOT / 'kernel/src/sync/sleep_lock.rs').read_text())
        self.vfs = strip_comments((BREENFS / 'vfs.rs').read_text())

    def test_mount_state_uses_the_sleeping_exclusion(self):
        state = r'(?m)^\s*state\s*:\s*MountLock<MountState<W>>\s*,'

        def assert_sleeping_state(source):
            mount = re.search(r'\bstruct\s+Mount<[^{}]*>\s*\{([^{}]*)\}', source)
            self.assertIsNotNone(mount)
            self.assertRegex(mount[1], state, 'Mount.state must use the sleeping MountLock')
            self.assertRegex(function(source, 'mount_recovered'),
                             r'\bstate\s*:\s*MountLock::new\(MountState\s*\{')

        assert_sleeping_state(self.vfs)
        spin_state = re.sub(state, '\n    state: Mutex<MountState<W>>,', self.vfs, count=1)
        with self.assertRaisesRegex(AssertionError, 'sleeping MountLock'):
            assert_sleeping_state(spin_state)

    def test_kernel_park_waits_on_a_checked_queue(self):
        # E2.2: the park goes through the park contract (task::park), which
        # refuses a context that may not sleep; only that refusal spins. Since
        # E2.4 the boot continuation reads no storage, so it is park::wait.
        self.assertRegex(self.lock, r'\binner\s*:\s*SleepLock<T>\s*,',
                         'MountLock must be a sync::SleepLock')
        park = kernel_arm(self.sleep, 'park')
        self.assertRegex(park, r'Err\(_\)\s*=>\s*core::hint::spin_loop\(\)',
                         'park must spin only where it cannot sleep')
        # No deadline: each release wakes the contenders it can read
        # (test_release_clears_the_lock_before_waking), and a lost wake is to
        # show as a hang rather than be covered by a timer (#4530).
        self.assertRegex(park, r'park::wait\(\s*&self\.queue\s*,\s*free\s*,\s*None\s*,',
                         'the park ends with a release, not a timer')
        self.assertRegex(function(self.sleep, 'lock'),
                         r'self\.parker\.park_for_turn\(\s*\|\|\s*!self\.held\.load\(Ordering::SeqCst\)\s*,',
                         'the enqueue must recheck the lock under the queue lock')
        for source in (self.lock, self.sleep):
            self.assertNotRegex(source, r'\.begin_wait\(', 'untimed begin_wait')
            self.assertNotIn('fn can_sleep', source, 'the park contract decides, not a private predicate')
        # The release can miss a contender only if the announce precedes the
        # recheck on the contender's side.
        self.assertLess(park.index('park::announce(&self.waiters)'),
                        park.index('park::wait('))
        self.assertLess(park.index('park::wait('),
                        park.index('park::withdraw(&self.waiters)'))

    def test_release_clears_the_lock_before_waking(self):
        release = function(self.sleep, 'release')
        store = release.index('self.held.store(false, Ordering::SeqCst)')
        self.assertLess(store, release.index('self.parker.hand_on()'))
        # The contenders are read after the store, and the kernel's read has
        # the waker's barrier (design §3.4).
        # tools/sync-host-tests drives the handing on itself.
        hand_on = function(self.sleep, 'hand_on')
        self.assertLess(hand_on.index('self.waiters.load(Ordering::SeqCst)'), hand_on.index('self.wake_one()'))
        self.assertLess(hand_on.index('crate::task::park::should_wake(&self.waiters)'),
                        hand_on.index('self.wake_one()'))
        drop = function(self.sleep[self.sleep.index('impl<T> Drop for SleepGuard'):], 'drop')
        self.assertIn('self.lock.release()', drop)
        # A MountGuard releases through the SleepGuard it holds.
        self.assertRegex(self.lock, r'\binner\s*:\s*SleepGuard<\'a,\s*T>\s*,')

    def test_x86_can_sleep_does_not_require_interrupts(self):
        # x86 syscalls ran with IF=0, where requiring interrupts made the park
        # unreachable (ext2 #728 review finding B1). Since E2.7 (design §4.3,
        # 2ce6ca5ce) syscalls run with interrupts enabled on both
        # architectures, so no syscall baseline masks them and a park with
        # them masked inside a syscall is refused. A masked context is refused
        # only when its baseline does not mask them; tools/park-host-tests
        # drives the production classifier over its whole input space.
        park = (ROOT / 'kernel/src/task/park.rs').read_text()
        self.assertIn('baseline_irqs_masked.store(false, Ordering::Relaxed)',
                      function(park, 'enter_syscall'))
        self.assertNotIn('cfg!(target_arch', function(park, 'enter_syscall'))
        core = (ROOT / 'kernel/src/task/park_core.rs').read_text()
        self.assertRegex(function(core, 'classify'),
                         r'if inputs\.irqs_masked && !inputs\.baseline_irqs_masked \{\s*'
                         r'return ParkContext::Atomic\(IrqsMasked\);')


if __name__ == '__main__':
    unittest.main()
