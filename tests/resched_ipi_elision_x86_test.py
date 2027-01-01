#!/usr/bin/env python3
"""Model-check the x86-64 reschedule-vector elision for lost wakes.

x86-64 takes ARM64's elision (tests/resched_sgi_elision_test.py): an elidable
reschedule request (a thread queued under the target's run-queue lock, or a
wake inbox entry) to an idle CPU whose idle loop is awake is posted and not
sent. Its parts are `request_resched_queued_x86`, `deliver_resched_ipi_x86`,
`resched_elided_x86`, `send_deferred_resched_ipis`, and the x86-64
`note_cpu_left_idle` in kernel/src/task/scheduler.rs, the shared
`IDLE_AWAKE`, `idle_mark_asleep`, `idle_mark_awake` and `idle_poll_for_work`
there, and `publish_idle` in kernel/src/task/scheduler/rq.rs, which publishes
a CPU's idle state at each release of its run-queue lock and makes a CPU
published leaving idle check its wake inbox.

This test compiles those functions as they are into the ARM64 test's harness:
a memory model in which each thread's plain stores wait in a store buffer
until a fence, a sequentially consistent store or a read-modify-write drains
it, under a deterministic scheduler that explores every interleaving and
drain order with up to two preemptions. The harness's waker calls the x86-64
request, with no lock held, or while it holds the lock of the queue that it put
the thread on, whose new length is not published yet, or its own. Under the same
lock it may also ask for an interrupt alone, to a CPU that runs another thread and
reschedules only for a posted request. The harness's interrupt publishes the CPU
leaving idle through `publish_idle`; `rq::idle_published` reads the modeled idle
flag. Every run must end with the woken thread run, or with an interrupt pending
at its CPU, or, for the check of the interval and POSIX timers, with the timer of a
CPU set for it. Twelve seeded defects must each be caught, and the x86-64 idle loop
and the inbox kick must keep the order this model assumes.

A second, single-threaded case compiles the idle loop's log drain
(`serial::drain_log_while` with the predicate the idle loop passes) against
the x86-64 delivery: a thread queued on an awake idle CPU during its drain has
its interrupt elided, so the drain must stop at the next burst on the posted
request itself (review of #3697).
"""

import importlib.util
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SCHEDULER = ROOT / "kernel/src/task/scheduler.rs"
RQ = ROOT / "kernel/src/task/scheduler/rq.rs"
SWITCH = ROOT / "kernel/src/interrupts/context_switch.rs"


def arm64_test():
    spec = importlib.util.spec_from_file_location("resched_sgi_elision_test",
                                                  ROOT / "tests/resched_sgi_elision_test.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# What the harness calls by a name that fits both architectures. The inbox kick
# (`kick_irq_wake_x86`) is modeled by the elidable delivery, whose order
# `inbox_kick_order` checks.
X86 = r"""
fn forget_deferred() { DEFERRED_RESCHED[WAKER].store(0, Ordering::Relaxed); }
fn deliver(target: usize, elidable: bool) { deliver_resched_ipi_x86(target, elidable); }
fn request_queued(target: usize) { request_resched_queued_x86(target); }
fn send_deferred() { send_deferred_resched_ipis(); }
fn leave_idle(cpu: usize) { publish_idle(cpu, false); }
fn kick_owed(_: usize) { unreachable!("ARM64 alone owes a pass"); }
fn send_reschedule(cpu: usize) { send_reschedule_vector_x86(cpu); }
fn arm_before_halt(cpu: usize) { arm_idle_wait_x86(cpu); }
mod apic {
    pub fn idle_is_regular() -> bool { true }
    pub fn idle_wait(deadline: u64) { if deadline != u64::MAX { crate::wake_scheduler(deadline); } }
}
fn interrupt_alone(target: usize) { send_reschedule_vector_x86(target); }

#[test]
fn an_interrupt_alone_does_not_discard_a_wake_asked_for_under_the_same_lock() {
    eprintln!("queued, a lock held, busy, interrupted too: {} schedules", explore(BUSY_WAKE, 0));
}

/// The waker holds run-queue locks alone.
static DEFER_SECTIONS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
mod process { pub fn defers_resched_ipis(_: usize) -> bool { false } }
mod interrupts { pub const RESCHEDULE_VECTOR: u8 = 0; }

/// The reschedule vector to the idle CPU: pending, and it ends a halt.
fn send_vector_x86(target: usize, _: u8) {
    assert_eq!(target, IDLE);
    step(|state, t| {
        // `apic::send_ipi` has an MFENCE before the register's write.
        drain_all(state, t);
        state.sgi_pending = true;
        if state.status[IDLE] == Status::Wfi {
            state.status[IDLE] = Status::Runnable;
        }
    });
}
"""

# Items extracted whole, by the line that starts each.
SCHEDULER_ITEMS = [
    "static IDLE_AWAKE:",
    "static RESCHED_SGI_SENT:",
    "static RESCHED_SGI_TO_SLEEPING_IDLE:",
    "static RESCHED_SGI_ELIDED:",
    "static RESCHED_SGI_SELF:",
    "static IDLE_POLLS:",
    "static IDLE_POLL_HITS:",
    "static IDLE_POLL_FIRST_HITS:",
    "const IDLE_POLL_NS:",
    "pub(crate) fn idle_mark_asleep(cpu: usize) {",
    "pub(crate) fn idle_mark_awake(cpu: usize) {",
    "pub(crate) fn idle_poll_for_work(cpu: usize, has_work: impl Fn() -> bool) -> bool {",
    "static DEFERRED_RESCHED:",
    "fn resched_ipi_deferred(me: usize) -> bool {",
    "pub fn send_deferred_resched_ipis() {",
    "pub(super) fn request_resched_queued_x86(cpu: usize) {",
    "fn deliver_resched_ipi_x86(target: usize, elidable: bool) {",
    "fn send_reschedule_vector_x86(cpu: usize) {",
    "fn resched_elided_x86(target: usize) -> bool {",
    "pub(super) fn note_cpu_left_idle(cpu: usize) {",
    "pub fn is_cpu_idle(cpu_id: usize) -> bool {",
    "fn work_waits_on(target: usize) -> bool {",
]
RQ_ITEMS = ["fn publish_idle(cpu: usize, idle: bool) {"]

MUTANTS = [
    ("the sender reads the idle loop's state without a fence",
     "    model_fence(Ordering::SeqCst);\n    let awake = IDLE_AWAKE[target]",
     "    let awake = IDLE_AWAKE[target]",
     "a_queued_wake_of_an_awake_idle_cpu_is_never_lost"),
    ("the idle loop checks the gate without a fence after marking itself asleep",
     "        IDLE_AWAKE[cpu].store(false, Ordering::Relaxed);\n        model_fence(Ordering::SeqCst);\n",
     "        IDLE_AWAKE[cpu].store(false, Ordering::Relaxed);\n",
     "a_queued_wake_of_an_awake_idle_cpu_is_never_lost"),
    ("the sender elides to any idle CPU, awake or not",
     "    if awake && idle {",
     "    if (awake || idle) && idle {",
     "a_queued_wake_of_an_awake_idle_cpu_is_never_lost"),
    ("a CPU leaving idle does not check its wake inbox",
     "    if wake_inbox_pending(cpu) {",
     "    if false && wake_inbox_pending(cpu) {",
     "an_inbox_wake_survives_the_cpu_leaving_idle"),
    ("the run queue's publication does not report a CPU leaving idle",
     "    if was && !idle {",
     "    if false && was && !idle {",
     "an_inbox_wake_survives_the_cpu_leaving_idle"),
    ("the sender decides while it holds the lock that the thread was queued under",
     "    if me < MAX_CPUS && resched_ipi_deferred(me) {",
     "    if false && me < MAX_CPUS && resched_ipi_deferred(me) {",
     "a_wake_asked_for_under_a_lock_is_never_lost"),
    ("the sender leaves a wake to an awake idle CPU, under the lock, without a request",
     "            RESCHED_REQUESTED[cpu].store(true, Ordering::Release);\n            if resched_elided_x86(cpu) {",
     "            if resched_elided_x86(cpu) {",
     "a_wake_asked_for_under_a_lock_is_never_lost"),
    ("an interrupt alone discards the request for the same CPU",
     "            if queued && work_waits_on(target) {",
     "            if false && queued && work_waits_on(target) {",
     "an_interrupt_alone_does_not_discard_a_wake_asked_for_under_the_same_lock"),
    ("the sender elides a request that is not elidable",
     "    if elidable && resched_elided_x86(target) {",
     "    if (elidable || true) && resched_elided_x86(target) {",
     "another_wake_survives_the_cpu_leaving_idle"),
    arm64_test().HALTED_MUTANT,
] + arm64_test().TIMER_MUTANTS


def item(source, head):
    at = source.index(head)
    line_start = source.rindex("\n", 0, at) + 1
    if head.startswith(("static ", "const ")):
        return source[line_start:source.index(";\n", at) + 2]
    return source[line_start:source.index("\n}\n", at) + 3]


def strip_cfg(text):
    return re.sub(r'(?m)^[ \t]*#\[cfg\(target_arch = "(?:x86_64|aarch64)"\)\]\n', "", text)


def extract():
    scheduler = SCHEDULER.read_text()
    rq = RQ.read_text()
    for head in SCHEDULER_ITEMS:
        if scheduler.count(head) != 1:
            raise SystemExit(f"anchor '{head}' is not unique in {SCHEDULER.name}")
    text = "\n".join(item(scheduler, head) for head in SCHEDULER_ITEMS)
    text += "\n" + item(rq, RQ_ITEMS[0]).replace("CPU_IDLE[", "CPU_IS_IDLE[").replace("super::", "")
    text = (strip_cfg(text).replace("pub(super) fn", "fn")
            .replace("rq::idle_published(", "is_cpu_idle(")
            .replace("core::sync::atomic::fence(", "model_fence(")
            .replace("rq::CPU_QUEUE_LEN[target].load(Ordering::Relaxed) != 0", "PUBLISHED[target].load(Ordering::Relaxed)"))
    return text + arm64_test().wake_current() + arm64_test().timer_checks("pub fn arm_idle_wait_x86(")


def harness():
    return arm64_test().HARNESS + X86


def body(source, head):
    start = source.index(head)
    return source[start:source.index("\n}\n", start)]


def idle_loop_order():
    """The idle loop marks itself awake, polls, masks interrupts, marks itself
    asleep, checks the gate (the posted request among it), sets its timer for the
    earliest deadline and then halts."""
    loop = body(SWITCH.read_text(), "pub fn idle_loop() -> ! {")
    awake = loop.find("idle_mark_awake(")
    poll = loop.find("idle_poll_for_work(")
    mask = loop.find("interrupts::disable()", poll)
    asleep = loop.find("idle_mark_asleep(", mask)
    gate = loop.find("if crate::task::scheduler::is_resched_wanted()", asleep)
    requested = loop.find("resched_requested_here()", gate)
    queued = loop.find("has_queued_work_here()", gate)
    timer = loop.find("arm_idle_wait_x86(", loop.find("RESCHEDULE_VECTOR", gate))
    halt = loop.find("enable_and_hlt()", gate)
    return 0 <= awake < poll < mask < asleep < gate < requested < timer < halt and gate < queued < timer


def inbox_kick_order():
    """`kick_irq_wake_x86` posts the request, then decides elision, then sends."""
    kick = body(SCHEDULER.read_text(), "fn kick_irq_wake_x86(cpu: usize) {")
    post = kick.find("RESCHED_REQUESTED[cpu].store(true")
    elide = kick.find("if resched_elided_x86(cpu) {")
    send = kick.find("try_send_reschedule(")
    return 0 <= post < elide < send


SERIAL = ROOT / "kernel/src/serial.rs"

# The idle loop's log drain, as it is, against the x86-64 delivery as it is:
# CPU 1 is idle and awake, its drain has a 300-burst backlog, and during the
# first burst CPU 0 queues a thread there. The request is elided, so the
# drain itself must stop at the next burst boundary, as the interrupt the
# request used to send stopped it.
DRAIN_MOCKS = r"""
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
const MAX_CPUS: usize = 8;
static RESCHED_REQUESTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static LOG_IDLE_DRAIN: AtomicBool = AtomicBool::new(false);
static SENT: AtomicBool = AtomicBool::new(false);
const SHORT_BURST: usize = 1;
const BACKLOG: u32 = 300;
thread_local! {
    static CPU: Cell<usize> = const { Cell::new(1) };
    static BURSTS: Cell<u32> = const { Cell::new(0) };
}
fn current_cpu_id_raw() -> usize { CPU.with(Cell::get) }
mod rq { pub fn idle_published(cpu: usize) -> bool { cpu == 1 } }
/// The local flag and the IRQ inbox: neither is written by a remote enqueue.
fn is_resched_wanted() -> bool { false }
/// The thread that CPU 0 queues is still there.
fn work_waits_on(_: usize) -> bool { true }
fn send_reschedule_vector_x86(_target: usize) { SENT.store(true, Ordering::SeqCst); }
fn write_notices() {}
#[allow(dead_code)]
enum Burst { Empty, Wrote, Busy }
fn write_burst(_limit: usize) -> Burst {
    let n = BURSTS.with(|b| { b.set(b.get() + 1); b.get() });
    if n == 1 {
        CPU.with(|c| c.set(0));
        deliver_resched_ipi_x86(1, true);
        CPU.with(|c| c.set(1));
    }
    if n >= BACKLOG { Burst::Empty } else { Burst::Wrote }
}
#[test]
fn the_idle_drain_stops_for_a_request_whose_interrupt_was_elided() {
    idle_mark_awake(1);
    idle_drain();
    assert!(!SENT.load(Ordering::SeqCst), "the request was sent, not elided: the case is vacuous");
    let bursts = BURSTS.with(Cell::get);
    assert_eq!(bursts, 1, "the drain wrote {bursts} bursts with a thread queued here and its request posted");
}
"""

DRAIN_SCHEDULER_ITEMS = [
    "static IDLE_AWAKE:",
    "static RESCHED_SGI_SENT:",
    "static RESCHED_SGI_TO_SLEEPING_IDLE:",
    "static RESCHED_SGI_ELIDED:",
    "pub(crate) fn idle_mark_awake(cpu: usize) {",
    "fn deliver_resched_ipi_x86(target: usize, elidable: bool) {",
    "fn resched_elided_x86(target: usize) -> bool {",
    "pub fn resched_requested_here() -> bool {",
]


def call_argument(source, head):
    """The text of the single argument of the call that starts at `head`."""
    start = source.index(head) + len(head)
    depth = 1
    for at in range(start, len(source)):
        depth += {"(": 1, ")": -1}.get(source[at], 0)
        if depth == 0:
            return source[start:at]
    raise SystemExit(f"unbalanced call at '{head}'")


def drain_model():
    scheduler = SCHEDULER.read_text()
    for head in DRAIN_SCHEDULER_ITEMS:
        if scheduler.count(head) != 1:
            raise SystemExit(f"anchor '{head}' is not unique in {SCHEDULER.name}")
    items = "\n".join(item(scheduler, head) for head in DRAIN_SCHEDULER_ITEMS)
    drain = item(SERIAL.read_text(), "pub fn drain_log_while(go_on: impl Fn() -> bool) {")
    loop = body(SWITCH.read_text(), "pub fn idle_loop() -> ! {")
    predicate = call_argument(loop, "crate::serial::drain_log_while(")
    caller = f"fn idle_drain() {{\n    drain_log_while({predicate});\n}}\n"
    text = strip_cfg(items + "\n" + drain + "\n" + caller)
    return DRAIN_MOCKS + text.replace("crate::task::scheduler::", "").replace("core::sync::atomic::Ordering", "Ordering")


def build(text, tmp, name):
    source = Path(tmp) / f"{name}.rs"
    binary = Path(tmp) / name
    source.write_text(text)
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition=2021", "--test", "-O", "-Dwarnings",
                    str(source), "-o", str(binary)], check=True)
    return binary


def main():
    failed = False
    if not idle_loop_order():
        print("FAIL: the x86-64 idle_loop no longer marks itself awake, polls, masks, marks itself asleep, "
              "checks the gate with the posted request, sets its timer and halts, in that order")
        failed = True
    if not inbox_kick_order():
        print("FAIL: kick_irq_wake_x86 no longer posts, then decides elision, then sends")
        failed = True
    section = extract()
    model = harness()
    with tempfile.TemporaryDirectory(prefix="resched-ipi-x86-") as tmp:
        drain = build(drain_model(), tmp, "drain")
        if subprocess.run([str(drain), "--test-threads=1"]).returncode != 0:
            print("FAIL: the idle loop's log drain runs on with an elided reschedule request posted")
            failed = True
        binary = build(model + section, tmp, "model")
        if subprocess.run([str(binary), "--test-threads=1", "--nocapture"]).returncode != 0:
            print("FAIL: a reschedule request was lost")
            failed = True
        for index, (label, old, new, test) in enumerate(MUTANTS):
            if section.count(old) != 1:
                raise SystemExit(f"mutant '{label}': its anchor is not unique in the source")
            binary = build(model + section.replace(old, new), tmp, f"mutant{index}")
            result = subprocess.run([str(binary), "--test-threads=1", "--exact", test],
                                    capture_output=True, text=True)
            caught = result.returncode != 0 and "lost wake" in result.stdout + result.stderr
            print(f"mutant '{label}': {'caught' if caught else 'NOT CAUGHT'} by {test}")
            failed |= not caught
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
