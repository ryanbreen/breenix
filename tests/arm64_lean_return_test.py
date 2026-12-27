"""F3 (gap plan M3): the ARM64 return path's pending-work word and the
per-thread CPU-time transitions.

The production code these drive, compiled on the host from the tree:
- `kernel/src/arch_impl/aarch64/return_work.rs`, whole, with its atomic type
  swapped for one that counts its loads and read-modify-writes;
- the pending-work test at the top of `check_need_resched_and_switch_arm64`
  (kernel/src/arch_impl/aarch64/context_switch.rs), from the word's load to
  the deferred-requeue read;
- the user/kernel transition and the charge (`Thread::switch_timer_mode`,
  `Thread::update_timer_cpu` in kernel/src/task/thread.rs, and the
  kernel-stretch methods of `ThreadSignals` in kernel/src/signal/types.rs),
  against a fake counter that runs at 1 GHz.

Cases:
- nothing pending: the return reads the word once, writes nothing, drains
  nothing and does not read the requeue slot;
- from its entry to the fast path's return, with the gated branches cut out,
  the return takes no lock and does no atomic read-modify-write, and the
  scheduling epoch it bumps is a store to a cache line of its own (T3's ring
  swaps, requeue swap and epoch fetch_add);
- each producer (a fault exit, an unqueued fatal exit, a deferred requeue)
  posts its bit after publishing its work, and the next return takes the bit
  and does the work; a fault exit is posted to every CPU, so any CPU's next
  return drains it, as before the word; work posted during a drain is found
  by the next return;
- the transition writes only the thread's own words (no read-modify-write, no
  clock conversion, no shared counter), and the charge splits user and system
  time from them: a charge on another CPU in the middle of a syscall and time
  blocked inside the kernel are each counted once and in the right mode;
- the #3412 review's interleavings, forced by hooks in the fake counter and
  the kernel-mode words: charges closer together than a microsecond, two
  charges whose interval and kernel-tick claims cross, a charge on another
  CPU in the middle of the return to user mode, and a stop whose tail would
  fall to the next run.
"""
from pathlib import Path
import re
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]
CONTEXT_SWITCH = 'kernel/src/arch_impl/aarch64/context_switch.rs'
RETURN_WORK = 'kernel/src/arch_impl/aarch64/return_work.rs'
PROCESS_TASK = 'kernel/src/task/process_task.rs'
THREAD = 'kernel/src/task/thread.rs'
TYPES = 'kernel/src/signal/types.rs'
SCHEDULER = 'kernel/src/task/scheduler.rs'


def read(rel):
    path = ROOT / rel
    return path.read_text() if path.exists() else ''


def item(source, signature):
    """The item that starts at `signature`, through its closing brace at the
    signature's indentation; None when the tree has no such item."""
    if signature not in source:
        return None
    start = source.index(signature)
    line = source[start:source.index('\n', start)]
    if line.rstrip().endswith('}'):
        return line
    end = '\n' + signature[:len(signature) - len(signature.lstrip())] + '}'
    return source[start:source.index(end, start) + len(end)]


def code_only(text):
    return re.sub(r'//[^\n]*', '', text)


def cut_statement(text, start):
    """`text` without the statement that begins at `start`: a `let` through
    the `;` that ends it at brace depth 0, an `if` through the brace that
    closes its block."""
    begin = text.index(start)
    is_let = start.startswith('let ')
    depth = 0
    for index in range(begin, len(text)):
        char = text[index]
        if char == '{':
            depth += 1
        elif char == '}':
            depth -= 1
            if depth == 0 and not is_let:
                return text[:begin] + text[index + 1:]
        elif char == ';' and depth == 0 and is_let:
            return text[:begin] + text[index + 1:]
    raise AssertionError(f'unterminated statement at {start!r}')


GATE_START = 'let return_work = super::return_work::pending(cpu_id_early);'
# The fault-exit drain's gate ends where the lock-free pre-checks begin; the
# deferred requeue's read follows the return-window test, which leaves the
# slot for a later exception.
GATE_PRECHECKS = '// ── Lock-free pre-checks'
REQUEUE_START = 'let cpu_id = cpu_id_early;'
GATE_END = '// Process deferred requeue BEFORE checking context_count.'


def return_gate(context_switch):
    """The return path's two pending-work statements: the fault-exit drain's
    gate and the deferred requeue's read."""
    body = item(context_switch, 'pub extern "C" fn check_need_resched_and_switch_arm64(') or ''
    if any(marker not in body for marker in (GATE_START, GATE_PRECHECKS, REQUEUE_START, GATE_END)):
        return None
    return (body[body.index(GATE_START):body.index(GATE_PRECHECKS)]
            + body[body.index(REQUEUE_START):body.index(GATE_END)])


GATE_MODEL = r'''
#![allow(dead_code)]
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static LOADS: Cell<u32> = Cell::new(0);
    static RMWS: Cell<u32> = Cell::new(0);
    static DRAINS: Cell<u32> = Cell::new(0);
    static SLOT_READS: Cell<u32> = Cell::new(0);
    static POST_DURING_DRAIN: Cell<bool> = Cell::new(false);
}

fn bump(counter: &'static std::thread::LocalKey<Cell<u32>>) {
    counter.with(|count| count.set(count.get() + 1));
}

/// `AtomicU32` for the extracted word, counting what the return path does to it.
pub struct CountingU32(std::sync::atomic::AtomicU32);
impl CountingU32 {
    pub const fn new(value: u32) -> Self { Self(std::sync::atomic::AtomicU32::new(value)) }
    pub fn load(&self, order: Ordering) -> u32 { bump(&LOADS); self.0.load(order) }
    pub fn fetch_or(&self, bits: u32, order: Ordering) -> u32 { bump(&RMWS); self.0.fetch_or(bits, order) }
    pub fn fetch_and(&self, bits: u32, order: Ordering) -> u32 { bump(&RMWS); self.0.fetch_and(bits, order) }
}

mod constants { pub const MAX_CPUS: usize = 8; }

mod return_work {
@RETURN_WORK@
}

mod process_task {
    pub fn drain_deferred_fault_sigsegv_exits() {
        crate::bump(&crate::DRAINS);
        // A fault exit queued on this CPU while the drain runs.
        if crate::POST_DURING_DRAIN.with(|post| post.replace(false)) {
            crate::return_work::post(0, crate::return_work::FAULT_EXITS);
        }
    }
}

/// The requeue slot, counting its reads.
struct Slot(AtomicU64);
impl Slot {
    fn swap(&self, value: u64, order: Ordering) -> u64 { bump(&SLOT_READS); self.0.swap(value, order) }
    fn store(&self, value: u64, order: Ordering) { self.0.store(value, order) }
}
static DEFERRED_REQUEUE: [Slot; 8] = [const { Slot(AtomicU64::new(0)) }; 8];

/// The production gate, for this CPU's return; the deferred requeue it read.
fn gate(cpu_id_early: usize) -> u64 {
@GATE@
    deferred_tid
}

fn counts() -> (u32, u32, u32, u32) {
    let take = |counter: &'static std::thread::LocalKey<Cell<u32>>| counter.with(|count| count.replace(0));
    (take(&LOADS), take(&RMWS), take(&DRAINS), take(&SLOT_READS))
}

/// The words are shared by the test threads: each case runs alone, from
/// clear words.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn begin() -> std::sync::MutexGuard<'static, ()> {
    let guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for cpu in 0..constants::MAX_CPUS {
        return_work::take(cpu, !0);
    }
    counts();
    guard
}

#[test]
fn a_return_with_nothing_pending_reads_one_word() {
    let _serial = begin();
    counts();
    assert_eq!(gate(5), 0);
    assert_eq!(counts(), (1, 0, 0, 0), "(word loads, word RMWs, drains, requeue-slot reads)");
}

#[test]
fn a_fault_exit_is_drained_by_the_next_return() {
    let _serial = begin();
    return_work::post(1, return_work::FAULT_EXITS);
    counts();
    assert_eq!(gate(1), 0);
    assert_eq!(counts().2, 1, "one drain");
    assert_eq!(return_work::pending(1), 0, "the bit was taken");
    counts();
    assert_eq!(gate(1), 0);
    assert_eq!(counts(), (1, 0, 0, 0), "the following return owes nothing");
}

#[test]
fn a_fault_exit_queued_during_a_drain_is_drained_by_the_return_after() {
    let _serial = begin();
    return_work::post(0, return_work::FAULT_EXITS);
    POST_DURING_DRAIN.with(|post| post.set(true));
    gate(0);
    assert_eq!(counts().2, 1);
    gate(0);
    assert_eq!(counts().2, 1, "the second return drains the exit posted during the first drain");
    gate(0);
    assert_eq!(counts().2, 0);
}

#[test]
fn a_deferred_requeue_is_read_by_the_next_return() {
    let _serial = begin();
    DEFERRED_REQUEUE[2].store(77, Ordering::Release);
    return_work::post(2, return_work::REQUEUE);
    counts();
    assert_eq!(gate(2), 77);
    let (_, _, drains, reads) = counts();
    assert_eq!((drains, reads), (0, 1));
    assert_eq!(gate(2), 0);
    assert_eq!(counts(), (1, 0, 0, 0));
}

#[test]
fn another_cpus_requeue_is_not_this_returns() {
    let _serial = begin();
    return_work::post(3, return_work::REQUEUE);
    counts();
    assert_eq!(gate(4), 0);
    assert_eq!(counts(), (1, 0, 0, 0));
    assert_eq!(return_work::take(3, return_work::REQUEUE), return_work::REQUEUE);
}

#[test]
fn a_fault_exit_is_drained_by_any_cpus_next_return() {
    let _serial = begin();
    // As before the word: any CPU's return drains every ring.
    return_work::post_all(return_work::FAULT_EXITS);
    for cpu in [6, 7] {
        counts();
        assert_eq!(gate(cpu), 0);
        let (loads, _, drains, reads) = counts();
        assert_eq!((loads, drains, reads), (1, 1, 0), "CPU {cpu}'s return drains");
        assert_eq!(return_work::pending(cpu), 0);
    }
}
'''


ACCOUNTING_MODEL = r'''
#![allow(dead_code)]
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

thread_local! {
    static NOW_NS: Cell<u64> = Cell::new(1_000_000);
    static READS: Cell<u32> = Cell::new(0);
    static READ_HOOK: RefCell<Option<(u32, Box<dyn FnOnce()>)>> = RefCell::new(None);
    static STORE_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

fn at(us: u64) { at_ns(us * 1000); }

fn at_ns(ns: u64) { NOW_NS.with(|now| now.set(1_000_000 + ns)); }

/// Run `hook` inside the `nth` counter read from now, before it returns:
/// another CPU acting while this one is at that point of its code.
fn on_read(nth: u32, hook: impl FnOnce() + 'static) {
    READS.with(|reads| reads.set(0));
    READ_HOOK.with(|slot| *slot.borrow_mut() = Some((nth, Box::new(hook))));
}

/// Run `hook` right after the next store to a kernel-mode word.
fn on_store(hook: impl FnOnce() + 'static) {
    STORE_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

fn disarm() {
    READ_HOOK.with(|slot| slot.borrow_mut().take());
    STORE_HOOK.with(|slot| slot.borrow_mut().take());
}

mod tsc {
    pub fn read_tsc() -> u64 {
        let nth = crate::READS.with(|reads| { reads.set(reads.get() + 1); reads.get() });
        let due = crate::READ_HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|(at, _)| *at == nth) { slot.take().map(|(_, hook)| hook) } else { None }
        });
        if let Some(hook) = due { hook(); }
        crate::NOW_NS.with(|now| now.get())
    }
    pub fn frequency_hz() -> u64 { 1_000_000_000 }
}

fn monotonic_micros() -> u64 { NOW_NS.with(|now| now.get()) / 1000 }

fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }

/// `AtomicU64` for the kernel-mode words, running the store hook.
#[derive(Default)]
pub struct Word(AtomicU64);
impl Word {
    pub fn load(&self, order: Ordering) -> u64 { self.0.load(order) }
    pub fn store(&self, value: u64, order: Ordering) {
        self.0.store(value, order);
        if let Some(hook) = STORE_HOOK.with(|slot| slot.borrow_mut().take()) { hook(); }
    }
    pub fn fetch_max(&self, value: u64, order: Ordering) -> u64 { self.0.fetch_max(value, order) }
}

#[derive(Default)]
pub struct ThreadSignals {
    pub cpu_clock: AtomicU64,
    pub in_user: AtomicBool,
    kernel_mark: Word,
    kernel_charged: Word,
    charging: AtomicBool,
    pub user_ns: AtomicU64,
    pub system_ns: AtomicU64,
}

@SIGNAL_CONSTS@

impl ThreadSignals {
@SIGNAL_METHODS@
}

#[derive(Default)]
pub struct CpuAccount { pub user_ns: AtomicU64, pub system_ns: AtomicU64 }

pub struct Thread { signals: ThreadSignals, cpu_account: Option<CpuAccount> }

impl Thread {
@THREAD_METHODS@

    /// The CPU's own account (`task::cpu_time`) is not under test here.
    fn account_mode(&self, _: bool) {}

    /// `Thread::set_running`'s clock statements.
    fn dispatch(&self) {
@SET_RUNNING_CLOCK@
    }

    fn split(&self) -> (u64, u64) {
        (self.signals.user_ns.load(Ordering::Relaxed), self.signals.system_ns.load(Ordering::Relaxed))
    }
}

fn running_in_user() -> Thread {
    let thread = Thread { signals: ThreadSignals::default(), cpu_account: Some(CpuAccount::default()) };
    thread.signals.in_user.store(true, Ordering::Relaxed);
    at(0);
    thread.dispatch();
    thread
}

#[test]
fn a_syscall_is_system_time_and_the_rest_user_time() {
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    at(15); thread.switch_timer_mode(true);
    at(25); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (20_000, 5_000));
    let account = thread.cpu_account.as_ref().unwrap();
    assert_eq!((account.user_ns.load(Ordering::Relaxed), account.system_ns.load(Ordering::Relaxed)), (20_000, 5_000));
}

#[test]
fn a_charge_in_the_middle_of_a_syscall_counts_each_tick_once() {
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    // Another CPU charges the thread's open interval (a CPU-time timer).
    at(12); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (10_000, 2_000));
    at(15); thread.switch_timer_mode(true);
    at(25); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (20_000, 5_000));
}

#[test]
fn time_blocked_inside_the_kernel_is_not_charged() {
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    // The syscall blocks: the switch stops the clock.
    at(12); thread.stop_timer_cpu();
    assert_eq!(thread.split(), (10_000, 2_000));
    // Woken and dispatched again, still inside the syscall.
    at(50); thread.dispatch();
    at(53); thread.switch_timer_mode(true);
    at(60); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (17_000, 5_000));
}

#[test]
fn a_stopped_clock_charges_nothing() {
    let thread = running_in_user();
    at(5); thread.stop_timer_cpu();
    at(9); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (5_000, 0));
}

fn remote(thread: &Thread) -> &'static Thread {
    // The thread outlives each case's hooks, which `disarm` drops.
    unsafe { &*(thread as *const Thread) }
}

#[test]
fn charges_closer_than_a_microsecond_keep_kernel_time_system_time() {
    // Review of #3412: a charge shorter than the elapsed clock's step took
    // kernel ticks against a zero interval, and a later charge reported user
    // time while the thread stayed in the kernel.
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    at(10); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (10_000, 0));
    for ns in [10_400, 10_800, 11_200, 11_600, 12_000] {
        at_ns(ns); thread.charge_timer_cpu();
    }
    assert_eq!(thread.split(), (10_000, 2_000), "the thread was in the kernel from 10 us");
}

#[test]
fn two_charges_racing_split_each_interval_once() {
    // Review of #3412: one CPU claims the interval to 20 us, a second claims
    // 20 to 22 us and its kernel ticks first; the first then found no kernel
    // ticks left and charged its whole interval as user time.
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    let other = remote(&thread);
    on_read(1, move || { at(22); other.charge_timer_cpu(); });
    at(20); thread.charge_timer_cpu();
    disarm();
    at(30); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (10_000, 20_000), "user 0-10 us, system 10-30 us");
    let account = thread.cpu_account.as_ref().unwrap();
    assert_eq!((account.user_ns.load(Ordering::Relaxed), account.system_ns.load(Ordering::Relaxed)), (10_000, 20_000));
}

#[test]
fn a_charge_during_the_return_to_user_mode_reads_the_kernel_stretch_whole() {
    // Review of #3412: a charge on another CPU between the two stores that
    // close a kernel stretch saw neither the open stretch nor its closed ticks.
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    let other = remote(&thread);
    on_store(move || other.charge_timer_cpu());
    at(20); thread.switch_timer_mode(true);
    disarm();
    assert_eq!(thread.split(), (10_000, 10_000));
    at(30); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (20_000, 10_000));
}

#[test]
fn a_stop_inside_the_kernel_leaves_no_kernel_time_to_the_next_run() {
    // Review of #3412: the stop's tail, after its charge read the counter,
    // was closed into the kernel total and charged to the next run.
    let thread = running_in_user();
    at(10); thread.switch_timer_mode(false);
    on_read(2, || at(21));
    at(20); thread.stop_timer_cpu();
    disarm();
    assert_eq!(thread.split(), (10_000, 10_000));
    at(50); thread.dispatch();
    at(53); thread.switch_timer_mode(true);
    at(60); thread.charge_timer_cpu();
    assert_eq!(thread.split(), (17_000, 13_000), "this run: system 50-53 us, user 53-60 us");
}
'''


def method_names_called(body):
    return set(re.findall(r'\.(\w+)\(', code_only(body)))


class Arm64LeanReturn(unittest.TestCase):
    def test_common_return_reads_one_word(self):
        context_switch = read(CONTEXT_SWITCH)
        gate = return_gate(context_switch)
        if gate is None:
            body = item(context_switch, 'pub extern "C" fn check_need_resched_and_switch_arm64(') or ''
            self.fail('the return path has no pending-work word: it drains the fault-exit rings '
                      f'unconditionally: {"drain_deferred_fault_sigsegv_exits" in body}')
        return_work = read(RETURN_WORK).replace(
            'use core::sync::atomic::{AtomicU32, Ordering};', 'use std::sync::atomic::Ordering;\n'
            'use super::CountingU32 as AtomicU32;')
        gate_code = gate.replace('super::return_work', 'return_work').replace(
            'crate::task::process_task::', 'process_task::')
        run_rust(self, GATE_MODEL.replace('@RETURN_WORK@', return_work).replace('@GATE@', gate_code))

    def test_common_return_takes_no_lock_before_its_decision(self):
        body = item(read(CONTEXT_SWITCH), 'pub extern "C" fn check_need_resched_and_switch_arm64(') or ''
        gate = return_gate(read(CONTEXT_SWITCH))
        self.assertIsNotNone(gate, 'no pending-work word')
        # The code before the word's test, and the deferred requeue it gates,
        # runs on each return: no lock and no read-modify-write.
        prefix = code_only(body[:body.index(GATE_START)])
        for forbidden in ('drain_deferred_fault_sigsegv_exits', '.lock(', 'try_local', '.swap(', 'fetch_',
                          'compare_exchange'):
            self.assertNotIn(forbidden, prefix, f'{forbidden} before the pending-work test')
        lean = code_only(gate)
        self.assertEqual(lean.count('pending('), 1)
        self.assertEqual(lean.count('drain_deferred_fault_sigsegv_exits'), 1)

    def test_common_return_writes_no_shared_word(self):
        """From the entry to the fast path's return, with the branches the
        pending-work word gates cut out, the return takes no lock and does no
        atomic read-modify-write (T3: the 128 ring swaps, the requeue swap and
        the epoch's fetch_add); the epoch is a store to a line of its own."""
        body = code_only(item(read(CONTEXT_SWITCH), 'pub extern "C" fn check_need_resched_and_switch_arm64(') or '')
        fast_end = body.find('if !current_blocked {')
        self.assertGreater(fast_end, 0, 'the fast path')
        common = body[:fast_end]
        for gated in ('if return_work & super::return_work::FAULT_EXITS != 0',
                      'let deferred_tid = if return_work & super::return_work::REQUEUE != 0',
                      'let deferred_already_processed = if deferred_tid != 0'):
            self.assertTrue(gated in common, f'the return path does not gate on the word: {gated}')
            common = cut_statement(common, gated)
        scheduler = code_only(read(SCHEDULER))
        epoch = item(scheduler, 'pub fn note_scheduling_epoch(cpu_id: usize) {') or ''
        self.assertIn('note_scheduling_epoch(cpu_id_early)', common)
        for name, text in (('check_need_resched_and_switch_arm64', common), ('note_scheduling_epoch', epoch)):
            for forbidden in ('.swap(', 'fetch_', 'compare_exchange', '.lock(', 'try_local', 'drain_deferred'):
                self.assertNotIn(forbidden, text, f'{forbidden} on the common return ({name})')
        slot = re.search(r'#\[repr\(C, align\(64\)\)\]\s*struct EpochSlot\(AtomicU64\);', scheduler)
        self.assertIsNotNone(slot, 'each CPU epoch on a cache line of its own')
        self.assertIn('static SCHEDULING_EPOCHS: [EpochSlot; MAX_CPUS]', scheduler)

    def test_each_producer_posts_after_publishing(self):
        process_task = code_only(read(PROCESS_TASK))
        defer = item(process_task, 'pub fn defer_fault_exit(') or ''
        unqueued = item(process_task, 'pub fn note_unqueued_fatal_exit(') or ''
        for name, body, publish in (('defer_fault_exit', defer, '.push(thread_id)'),
                                    ('note_unqueued_fatal_exit', unqueued, 'UNQUEUED_FATAL_EXITS.store(true')):
            self.assertIn(publish, body, name)
            # Each CPU's word: any CPU's next return drains the rings, as
            # before the word.
            post = body.find('return_work::post_all(crate::arch_impl::aarch64::return_work::FAULT_EXITS)')
            self.assertGreater(post, body.index(publish), f'{name} posts FAULT_EXITS to each CPU after publishing')
        # Each of the two stores of a deferred requeue posts REQUEUE on the
        # next statement.
        context_switch = code_only(read(CONTEXT_SWITCH))
        stores = [m.start() for m in re.finditer(r'DEFERRED_REQUEUE\[cpu_id\]\.(store\(deferred_tid|swap\(old_id)',
                                                 context_switch)]
        self.assertEqual(len(stores), 2, 'the two stores of a deferred requeue')
        for start in stores:
            following = context_switch[start:].split(';', 2)[1]
            self.assertIn('return_work::post(cpu_id, super::return_work::REQUEUE)', following)

    def test_transition_writes_only_the_threads_words(self):
        thread = read(THREAD)
        types = read(TYPES)
        switch = item(thread, '    fn switch_timer_mode(&self, user: bool) {') or ''
        self.assertTrue(switch, 'switch_timer_mode')
        # The undispatched thread's first transition starts its clock; each
        # other transition does what remains.
        common = re.sub(r'if self\.signals\.cpu_clock\.load\(Ordering::Relaxed\) == 0 \{\s*'
                        r'self\.start_undispatched_clock\(\);\s*\}', '', code_only(switch))
        bodies = [common]
        for name in sorted(method_names_called(common) & {'enter_kernel_mode', 'leave_kernel_mode'}):
            bodies.append(item(types, f'    pub(crate) fn {name}(&self) {{') or '')
        if 'open_kernel_stretch' in ''.join(bodies):
            bodies.append(item(types, '    fn open_kernel_stretch(') or '')
        for forbidden in ('fetch_', 'compare_exchange', 'monotonic_micros', 'update_timer_cpu', 'user_ns',
                          'system_ns', 'cpu_account'):
            for body in bodies:
                self.assertNotIn(forbidden, code_only(body), f'{forbidden} in a user/kernel transition')

    def test_charges_split_user_and_system_time(self):
        thread = read(THREAD)
        types = read(TYPES)
        signal_methods = [item(types, signature) for signature in (
            '    pub(crate) fn enter_kernel_mode(', '    fn open_kernel_stretch(', '    pub(crate) fn leave_kernel_mode(',
            '    fn kernel_ticks_at(', '    fn begin_charge(', '    fn end_charge(', '    pub(crate) fn start_run(',
            '    pub(crate) fn charge_run(', '    fn ticks_ns(')]
        consts = re.findall(r'^const KERNEL_OPEN: u64 = [^;]*;$', types, re.M)
        thread_methods = [item(thread, signature) for signature in (
            '    fn update_timer_cpu(&self, stop: bool) {', '    fn start_undispatched_clock(&self) {',
            '    pub fn charge_timer_cpu(&self) {', '    pub fn stop_timer_cpu(&self) {',
            '    fn switch_timer_mode(&self, user: bool) {')]
        set_running = item(thread, '    pub fn set_running(&mut self) {') or ''
        start = 'crate::arch_without_interrupts(|| self.signals.start_run(false));'
        if None in signal_methods or None in thread_methods or start not in set_running or len(consts) != 1:
            self.fail('no per-thread kernel-mode word with one charger per run interval')
        clock = set_running[set_running.index(start):set_running.rindex('}')]
        code = (ACCOUNTING_MODEL
                .replace('@SIGNAL_CONSTS@', consts[0])
                .replace('@SIGNAL_METHODS@', '\n'.join(signal_methods))
                .replace('@THREAD_METHODS@', '\n'.join(thread_methods))
                .replace('@SET_RUNNING_CLOCK@', clock)
                .replace('crate::time::tsc::', 'tsc::')
                .replace('crate::signal::monotonic_micros', 'monotonic_micros')
                .replace('crate::arch_without_interrupts', 'arch_without_interrupts')
                .replace('#[cold]', '').replace('#[inline]', ''))
        run_rust(self, code)


if __name__ == '__main__':
    unittest.main()
