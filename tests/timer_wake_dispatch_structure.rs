//! Structural ratchet for #766: a late timer wake is dispatched at the HEAD of
//! its ready queue, not at the tail.
//!
//! `Scheduler::wake_expired_timers` (`kernel/src/task/scheduler.rs`) pops
//! entries only while `wake_time <= now`, so a thread it enqueues is one whose
//! sleep deadline has already passed. It used to enqueue those at the
//! TAIL of the target ready queue. On x86 `MAX_CPUS` is 1, so that is the one
//! queue the runnable threads share, and the woken thread then waited for each
//! thread ahead of it to exhaust a full quantum -- measured in #766 as a
//! wake-to-dispatch overrun of p90 2592 ms and max 10318 ms over 324 trials.
//!
//! What is pinned here is the SHAPE, not a line number and not a diff:
//!
//! * inside `wake_expired_timers`, a late wake is enqueued with `push_front`,
//!   and the promotion is bounded by `timer_wake_promotion_open`: a tail
//!   `push_back` may appear only alongside that check. An unbounded head
//!   enqueue starves the queue -- a thread that sleeps a millisecond in a loop
//!   is late again on the next pass and goes back to the head -- so a future edit that
//!   drops the bound reddens this, as does one that reverts to a plain tail
//!   enqueue;
//! * the `QUANTUM_TICKS` the #766 oracle prints its `quantum_ms` from equals the
//!   `TIME_QUANTUM` literal in BOTH timer interrupt handlers, so the oracle's
//!   reported bound cannot silently drift from the quantum the scheduler
//!   actually runs (the two `TIME_QUANTUM` declarations are private, and the
//!   x86 one lives in a Tier-1 file this change has no reason to edit);
//! * the oracle is `boot_tests`-only and is called from both architectures'
//!   boot paths, so the two arches run the same leg;
//! * the x86 boot-test gate asserts the marker, the x86 and aarch64 production
//!   gates assert its ABSENCE, and the aarch64 strict gate asserts it -- a leg
//!   no gate reads is a leg that cannot fail.
//!
//! The `#[should_panic]` legs are the anti-vacuity proof: they run the same
//! assertion bodies against in-memory sources carrying the pre-#766 shape and
//! assert that the assertions fail. The mutation applied to the real file on
//! disk, and its exit status, is recorded in
//! `docs/planning/green-program/timekeeping/766-TIMER-WAKE-DISPATCH-2026-09-06.md`.

use std::fs;
use std::path::PathBuf;

const SCHEDULER_SOURCE: &str = "kernel/src/task/scheduler.rs";
const ORACLE_SOURCE: &str = "kernel/src/task/timer_wake_oracle.rs";
const TASK_MOD_SOURCE: &str = "kernel/src/task/mod.rs";
const X86_MAIN_SOURCE: &str = "kernel/src/main.rs";
const AARCH64_MAIN_SOURCE: &str = "kernel/src/main_aarch64.rs";
const X86_TIMER_SOURCE: &str = "kernel/src/interrupts/timer.rs";
const AARCH64_TIMER_SOURCE: &str = "kernel/src/arch_impl/aarch64/timer_interrupt.rs";
const X86_BOOT_TESTS_GATE: &str = "docker/qemu/run-x86-boot-tests.sh";
const X86_PROD_GATE: &str = "docker/qemu/run-x86-prod-profile-boot-test.sh";
const AARCH64_STRICT_GATE: &str = "docker/qemu/run-aarch64-boot-test-strict.sh";
const AARCH64_PROD_GATE: &str = "docker/qemu/run-aarch64-prod-profile-boot-test.sh";

/// The marker's fixed prefix. Everything after it is per-boot numbers.
const MARKER_PREFIX: &str = "[TIMER_WAKE_LATENCY_ORACLE:";

fn read(path: &str) -> String {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", full.display()))
}

/// The text of the first item whose opening line contains `header`, up to the
/// closing brace at that line's own indentation. Same helper shape
/// `tests/ring_span_report_site_structure.rs` uses: it finds the item by what
/// it is called, not by where it sits.
fn item_body(source: &str, header: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.contains(header))
        .unwrap_or_else(|| panic!("no `{header}` in the source under test"));
    let indent = lines[start].len() - lines[start].trim_start().len();
    let terminator = format!("{}}}", " ".repeat(indent));
    let end = lines[start..]
        .iter()
        .position(|line| *line == terminator)
        .unwrap_or_else(|| panic!("no terminator for `{header}`"))
        + start;
    lines[start..=end].join("\n")
}

/// Lines of `body` that are code (not a `//` comment) and mention `needle`.
fn code_lines_mentioning<'a>(body: &'a str, needle: &str) -> Vec<&'a str> {
    body.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| line.contains(needle))
        .collect()
}

/// The assertion body shared by the real-source test and its mutation legs.
fn assert_late_wakes_go_to_the_head(body: &str) {
    let bounded = !code_lines_mentioning(body, "timer_wake_promotion_open(").is_empty();
    let tail = code_lines_mentioning(body, "push_back(");
    assert!(
        tail.is_empty() || bounded,
        "`wake_expired_timers` must not enqueue at the tail of a ready queue except when \
         `timer_wake_promotion_open` refuses a promotion: every entry it pops has a deadline \
         that already passed, and a tail enqueue makes the woken thread wait a full round \
         robin behind threads that are not late at all (#766). Offending line(s): {tail:?}"
    );
    let head = code_lines_mentioning(body, "push_front(");
    assert!(
        !head.is_empty(),
        "`wake_expired_timers` must enqueue a late wake at the HEAD of its target ready queue \
         (#766); no `push_front(` call was found in it, so either the enqueue moved out of this \
         function or it stopped happening at all"
    );
    assert!(
        bounded,
        "`wake_expired_timers` must bound head promotion with `timer_wake_promotion_open`: an \
         unbounded head enqueue lets threads that sleep briefly in a loop take every dispatch \
         and starve every thread behind them in the queue"
    );
}

/// Value of a `const <name>: <ty> = <literal>;` declaration, by name.
fn const_literal(source: &str, name: &str) -> u64 {
    let needle = format!("const {name}");
    let line = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .find(|line| line.contains(&needle) && line.contains('='))
        .unwrap_or_else(|| panic!("no `const {name}` declaration in the source under test"));
    let value = line
        .split('=')
        .nth(1)
        .unwrap_or_else(|| panic!("no value on `{line}`"));
    let digits: String = value
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit() || *c == '_')
        .filter(|c| *c != '_')
        .collect();
    digits
        .parse()
        .unwrap_or_else(|error| panic!("`{line}` does not carry an integer literal: {error}"))
}

/// The assertion body shared by the real-source test and its mutation leg.
fn assert_quantum_agrees(oracle: &str, x86_timer: &str, aarch64_timer: &str) {
    let declared = const_literal(oracle, "QUANTUM_TICKS");
    let x86 = const_literal(x86_timer, "TIME_QUANTUM");
    let aarch64 = const_literal(aarch64_timer, "TIME_QUANTUM");
    assert_eq!(
        declared, x86,
        "the #766 oracle prints its `quantum_ms` (and therefore the bound it is read against) \
         from QUANTUM_TICKS={declared}, but the x86 timer interrupt handler runs TIME_QUANTUM={x86} \
         ticks. Update the oracle's copy, or the number on the marker is not the quantum the \
         scheduler enforces."
    );
    assert_eq!(
        declared, aarch64,
        "the #766 oracle prints its `quantum_ms` from QUANTUM_TICKS={declared}, but the aarch64 \
         timer interrupt handler runs TIME_QUANTUM={aarch64} ticks."
    );
}

#[test]
fn a_late_timer_wake_is_enqueued_at_the_head() {
    let source = read(SCHEDULER_SOURCE);
    let scheduler = source
        .find("impl Scheduler {")
        .expect("no `impl Scheduler` in the source under test");
    assert_late_wakes_go_to_the_head(&item_body(&source[scheduler..], "pub fn wake_expired_timers("));
}

/// #1649: x86_64 expires a CPU's deadlines under its run-queue lock
/// (`rq::expire_heap`), and a late wake found there goes to the head of its
/// target queue the same way: `place` asked to promote, which enqueues at the
/// front only while that queue's promotion is open.
#[test]
fn a_late_timer_wake_expired_under_a_run_queue_lock_is_enqueued_at_the_head() {
    let source = read("kernel/src/task/scheduler/rq.rs");
    let expire = item_body(&source, "fn expire_heap(");
    assert!(
        !code_lines_mentioning(&expire, "place_woken(local, Some(source), tid, target, true)").is_empty()
            && !code_lines_mentioning(&expire, "place_woken(local, None, tid, target, true)").is_empty(),
        "`rq::expire_heap` must place a late timer wake with promotion asked for"
    );
    let woken = item_body(&source, "fn place_woken(");
    assert!(
        !code_lines_mentioning(&woken, "place(local, source, tid, cpu, promote, pinned)").is_empty(),
        "`rq::place_woken` must hand the promotion to `place`"
    );
    let place = item_body(&source, "fn place(");
    assert!(
        code_lines_mentioning(&place, "push_back(").is_empty(),
        "`rq::place` must enqueue through `Held::enqueue`, whose front argument carries the promotion"
    );
    // One closure queues the thread on whichever CPU it goes to, so its
    // `promotion_open(held)` bounds every destination.
    for needle in ["promotion_open(held)", "enqueue(tid, front)", "promoted_wake = Some(tid)"] {
        assert!(
            !code_lines_mentioning(&place, needle).is_empty(),
            "`rq::place` must bound head promotion by the target's `promotion_open`: missing `{needle}`"
        );
    }
}

#[test]
fn the_oracle_reports_the_quantum_the_scheduler_enforces() {
    assert_quantum_agrees(
        &read(ORACLE_SOURCE),
        &read(X86_TIMER_SOURCE),
        &read(AARCH64_TIMER_SOURCE),
    );
}

#[test]
fn the_oracle_is_boot_tests_only_and_runs_on_both_architectures() {
    let task_mod = read(TASK_MOD_SOURCE);
    let module_line = task_mod
        .lines()
        .position(|line| line.contains("pub mod timer_wake_oracle;"))
        .expect("kernel/src/task/mod.rs must register the #766 oracle module");
    let guard = task_mod
        .lines()
        .nth(module_line - 1)
        .expect("a module declaration cannot be the first line of the file");
    assert!(
        guard.contains(r#"cfg(feature = "boot_tests")"#),
        "the #766 oracle makes 8 threads CPU-bound on purpose and must stay out of the shipped \
         kernel, so its module declaration must sit under \
         `#[cfg(feature = \"boot_tests\")]`; found `{guard}`"
    );

    for (path, source) in [
        (X86_MAIN_SOURCE, read(X86_MAIN_SOURCE)),
        (AARCH64_MAIN_SOURCE, read(AARCH64_MAIN_SOURCE)),
    ] {
        let call = source
            .lines()
            .position(|line| line.contains("timer_wake_oracle::run()"))
            .unwrap_or_else(|| {
                panic!(
                    "{path} must call the #766 oracle: the two architectures \
                 run the same leg, and an arm that is never called cannot fail"
                )
            });
        let guard = source
            .lines()
            .nth(call - 1)
            .unwrap_or_else(|| panic!("{path}: the call cannot be the first line of the file"));
        assert!(
            guard.contains(r#"feature = "boot_tests""#),
            "{path} must call the #766 oracle under `feature = \"boot_tests\"`; found `{guard}`"
        );
    }
}

#[test]
fn the_gates_read_the_marker() {
    for path in [X86_BOOT_TESTS_GATE, AARCH64_STRICT_GATE] {
        assert!(
            read(path).contains(MARKER_PREFIX),
            "{path} must assert `{MARKER_PREFIX}...`: a leg no gate reads is a leg that cannot \
             fail (#766)"
        );
    }
    for path in [X86_PROD_GATE, AARCH64_PROD_GATE] {
        assert!(
            read(path).contains(MARKER_PREFIX),
            "{path} must assert `{MARKER_PREFIX}...` is ABSENT: the oracle is boot_tests-only, \
             and a count of 0 on the shipped profile is a reading where a silent absence is an \
             assumption (#766)"
        );
    }
}

// ---------------------------------------------------------------------------
// Anti-vacuity. Each leg feeds the assertion body above the pre-#766 shape and
// asserts that the assertion rejects it.
// ---------------------------------------------------------------------------

const TAIL_ENQUEUE_BODY: &str = r#"    pub fn wake_expired_timers(&mut self) {
        while let Some(&Reverse((wake_time, tid))) = self.timer_heap.peek() {
            if let Some(target) = self.find_target_cpu_for_wakeup(tid) {
                self.per_cpu_queues[target].push_back(tid);
            }
        }
    }"#;

const NO_ENQUEUE_BODY: &str = r#"    pub fn wake_expired_timers(&mut self) {
        while let Some(&Reverse((wake_time, tid))) = self.timer_heap.peek() {
            let _ = tid;
        }
    }"#;

const UNBOUNDED_HEAD_BODY: &str = r#"    pub fn wake_expired_timers(&mut self) {
        while let Some(&Reverse((wake_time, tid))) = self.timer_heap.peek() {
            if let Some(target) = self.find_target_cpu_for_wakeup(tid) {
                self.per_cpu_queues[target].push_front(tid);
            }
        }
    }"#;

#[test]
#[should_panic(expected = "must bound head promotion")]
fn the_head_check_rejects_an_unbounded_head_enqueue() {
    assert_late_wakes_go_to_the_head(UNBOUNDED_HEAD_BODY);
}

#[test]
#[should_panic(expected = "must not enqueue at the tail")]
fn the_head_check_rejects_a_tail_enqueue() {
    assert_late_wakes_go_to_the_head(TAIL_ENQUEUE_BODY);
}

#[test]
#[should_panic(expected = "must enqueue a late wake at the HEAD")]
fn the_head_check_rejects_a_body_with_no_enqueue_at_all() {
    assert_late_wakes_go_to_the_head(NO_ENQUEUE_BODY);
}

#[test]
#[should_panic(expected = "x86 timer interrupt handler runs TIME_QUANTUM")]
fn the_quantum_check_rejects_a_drifted_x86_quantum() {
    assert_quantum_agrees(
        "const QUANTUM_TICKS: u64 = 10;",
        "const TIME_QUANTUM: u32 = 4;",
        "const TIME_QUANTUM: u32 = 10;",
    );
}

#[test]
#[should_panic(expected = "aarch64 timer interrupt handler runs TIME_QUANTUM")]
fn the_quantum_check_rejects_a_drifted_aarch64_quantum() {
    assert_quantum_agrees(
        "const QUANTUM_TICKS: u64 = 10;",
        "const TIME_QUANTUM: u32 = 10;",
        "const TIME_QUANTUM: u32 = 7;",
    );
}

#[test]
fn barrier_coordinator_is_schedulable_during_partial_peer_release() {
    let source = read(ORACLE_SOURCE);
    let entry = item_body(&source, "pub fn run()");
    assert!(
        entry.contains("kthread_run(run_coordinator, \"t766_coord\")"),
        "idle cannot finish releasing peers while a CPU-bound peer is runnable"
    );
    assert!(!entry.contains("run_coordinator();"));
    assert!(entry.contains("kthread_join(&handle)"));
    let coordinator = item_body(&source, "fn run_coordinator()");
    assert!(coordinator.contains("kthread_unpark(handle)"));
    assert!(coordinator.contains("if index == 0"));
    assert!(coordinator.contains("scheduler::yield_current()"));
    assert!(coordinator.contains("arch_halt_with_interrupts()"));
    let emitter = item_body(&source, "fn emit(");
    assert!(emitter.contains("backstops == 0"));
    assert!(emitter.contains("overrun_ms <= BOUND_MS"));
}

#[test]
fn partial_release_model_distinguishes_idle_from_a_queued_coordinator() {
    use std::collections::VecDeque;
    // Peer 0 is released, then preempts the coordinator before peer one
    // is released. Runnable work excludes idle, exactly as schedule() does.
    // Peers keep running until the sleeper completes; it needs both peers.
    fn barrier_completes(coordinator_is_idle: bool) -> bool {
        let mut queue = VecDeque::from([0]);
        if !coordinator_is_idle {
            queue.push_back(2);
        }
        let mut started = [false; 2];
        for _ in 0..8 {
            match queue.pop_front() {
                Some(2) => queue.push_back(1),
                Some(peer) => {
                    started[peer] = true;
                    queue.push_back(peer);
                }
                None => break,
            }
            if started == [true, true] {
                return true;
            }
        }
        false
    }
    assert!(!barrier_completes(true));
    assert!(barrier_completes(false));
    let scheduler = read(SCHEDULER_SOURCE);
    assert!(item_body(&scheduler, "pub fn schedule(&mut self)")
        .contains("current_id != self.cpu_state[Self::current_cpu_id()].idle_thread"));
}

// DEV-242(3d): the stale-timer-entry oracle
// (`test_stale_timer_entry_cannot_end_later_wait`, registry.rs) publishes and
// completes wait A and arms wait B in one scheduler hold. Until B's record is
// armed, a disposal of A's entry is attributed to A's record, so with the two
// in separate holds a preemption at the end of the first, or another CPU's
// `publish_timer_deadline`, could take A's entry before B existed (2 of 50
// service-sequence boots at cd5b55bca). The precondition, A's entry still
// held or already counted once B is armed, is checked in that same hold.

const REGISTRY_SOURCE: &str = "kernel/src/test_framework/registry.rs";

fn assert_stale_timer_waits_share_one_hold(body: &str) {
    let code: String = body
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let at = |needle: &str| {
        code.find(needle)
            .unwrap_or_else(|| panic!("the stale-timer oracle no longer calls `{needle}`"))
    };
    let room = at("reserve_timer_room_for_gate(");
    let a = at("block_current_for_io_with_timeout(Some(deadline_a))");
    let completed = at("unblock_for_io(tid)");
    let b = at("block_current_for_timer(deadline_b)");
    let held = at("timer_heap_holds_for_gate(deadline_a, tid)");
    let parked = at("yield_current()");
    assert!(
        a < completed && completed < b && b < held && held < parked,
        "the stale-timer oracle must publish A, complete A, arm B and check A's entry, in that \
         order, before it parks"
    );
    assert!(
        !code[a..held].contains("with_scheduler("),
        "the stale-timer oracle must arm wait B in the same scheduler hold that completes wait A: \
         between two holds, A's entry can be disposed of while A's record is still the thread's"
    );
    // A full heap compacts on push and drops A's dead entry with no pop
    // record, so B's own push could lose it on a correct kernel: room for
    // both pushes is reserved first, in the same hold.
    assert!(
        room < a && !code[room..a].contains("with_scheduler("),
        "the stale-timer oracle must reserve its CPU heap's room for A and B in the same hold, \
         before A's push"
    );
    for marker_field in ["a_held_at_b=", "a_counted_at_b="] {
        assert!(code.contains(marker_field), "the stale-timer marker lost `{marker_field}`");
    }
    for verdict in [
        "if !a_entry_present_at_b {",
        "if woke_at < deadline_b {",
        "record.own_entry != TimerPop::WakeTimeSet",
        "if record.stale_entries == 0 {",
    ] {
        assert!(code.contains(verdict), "the stale-timer oracle lost `{verdict}`");
    }
}

#[test]
fn the_stale_timer_oracle_arms_both_waits_in_one_hold() {
    let registry = read(REGISTRY_SOURCE);
    assert_stale_timer_waits_share_one_hold(&item_body(
        &registry,
        "fn test_stale_timer_entry_cannot_end_later_wait()",
    ));
    let scheduler = read(SCHEDULER_SOURCE);
    assert!(item_body(&scheduler, "fn timer_heap_holds_for_gate(")
        .contains("self.timer_heap.heaps.iter().any(|heap| heap.holds(Reverse((wake_time, tid))))"));
    let room = item_body(&scheduler, "fn reserve_timer_room_for_gate(");
    assert!(
        room.contains("Self::current_cpu_id()") && room.contains(".reserve_more(extra)"),
        "the oracle's room must be reserved on the current CPU's heap"
    );
    let heap = read("kernel/src/task/scheduler/deadline_heap.rs");
    assert!(item_body(&heap, "fn reserve_more(").contains("self.heap.try_reserve(extra)"));
}

/// The oracle's shape at 2bbf34b94: one hold, but no room reserved, so B's
/// own push could compact A's entry away on a correct kernel.
const NO_ROOM_BODY: &str = r#"fn test_stale_timer_entry_cannot_end_later_wait() -> TestResult {
    let armed = crate::task::scheduler::with_scheduler(|sched| {
        if !sched.block_current_for_io_with_timeout(Some(deadline_a)) {
            return Err("wait A did not complete before its deadline");
        }
        sched.unblock_for_io(tid);
        sched.block_current_for_timer(deadline_b);
        Ok(sched.timer_heap_holds_for_gate(deadline_a, tid))
    });
    crate::task::scheduler::yield_current();
    let _ = "a_held_at_b=a_counted_at_b=";
    if !a_entry_present_at_b {
    }
    if woke_at < deadline_b {
    }
    if record.deadline_ns != deadline_b || record.own_entry != TimerPop::WakeTimeSet {
    }
    if record.stale_entries == 0 {
    }
}"#;

#[test]
#[should_panic(expected = "reserve_timer_room_for_gate")]
fn the_room_check_rejects_a_hold_without_reserved_room() {
    assert_stale_timer_waits_share_one_hold(NO_ROOM_BODY);
}

/// The oracle's shape on main before DEV-242(3d): A and B in separate holds.
const SPLIT_HOLD_BODY: &str = r#"fn test_stale_timer_entry_cannot_end_later_wait() -> TestResult {
    let completed_early = crate::task::scheduler::with_scheduler(|sched| {
        sched.reserve_timer_room_for_gate(TIMER_ROOM);
        if !sched.block_current_for_io_with_timeout(Some(deadline_a)) {
            return false;
        }
        sched.unblock_for_io(tid);
        true
    })
    .unwrap_or(false);
    crate::task::scheduler::with_scheduler(|sched| {
        sched.block_current_for_timer(deadline_b);
        sched.timer_heap_holds_for_gate(deadline_a, tid)
    });
    crate::task::scheduler::yield_current();
    println!("a_held_at_b={} a_counted_at_b={}", held, counted);
    if !a_entry_present_at_b {
    }
    if woke_at < deadline_b {
    }
    if record.deadline_ns != deadline_b || record.own_entry != TimerPop::WakeTimeSet {
    }
    if record.stale_entries == 0 {
    }
}"#;

#[test]
#[should_panic(expected = "must arm wait B in the same scheduler hold")]
fn the_one_hold_check_rejects_split_holds() {
    assert_stale_timer_waits_share_one_hold(SPLIT_HOLD_BODY);
}
