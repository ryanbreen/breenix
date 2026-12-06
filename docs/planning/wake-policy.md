# Wake policy (futex economy and reschedule SGIs)

Branch `sched/wake-policy-20261206`. Two changes: pthread condition variables
make a futex wake only when a thread waits, and ARM64 sends a reschedule SGI
for a wake only when the target CPU cannot see it without one.

## Design

### Condition variables (`libs/libbreenix-libc/src/pthread.rs`)

- A waiter increments `waiting` (sequentially consistent) before it reads the
  sequence and before it releases the mutex.
- `pthread_cond_signal` and `pthread_cond_broadcast` read `waiting` first and
  return without a futex call when it is 0. Otherwise they move the sequence
  and wake, as before.
- The two sides form a store-buffer pair: a signaller that reads 0 came before
  the waiter's increment, so that waiter entered its wait after the signal.
- A cancelled waiter that consumed a sequence move passes the wake on only
  when another thread still waits.
- Test: `libs/libbreenix-libc/tests/cond_model.py` compiles the section
  against a model futex, mutex and cancellation and explores the schedules of
  five scenarios within two preemptions (5 of 5 pass); three seeded mutations
  are each caught as a lost wakeup (3 of 3).

### Reschedule SGIs (`kernel/src/task/scheduler.rs`, ARM64)

- One SGI per wake. The run-queue wake path already sent one SGI to the
  woken thread's CPU. The paths still under the global lock (spawn, deferred
  requeue, the pending-next handoff, and unblock, signal and child exit when
  the run queues are not live) broadcast to idle CPUs; they now send one SGI
  toward the queue's CPU (`send_resched_ipi_toward`).
- The SGI targets one CPU by affinity in ICC_SGI1R_EL1 (`gic::send_sgi`), per
  the GICv3 architecture specification's target-list routing, with the
  routing-mode bit (IRM) clear rather than the all-but-self mode.
- No SGI to an awake idle CPU. `IDLE_AWAKE[cpu]` is set by `idle_loop_arm64`
  when it starts and after each wait, and cleared with interrupts masked,
  then fenced, just before the gate check that precedes WFI
  (`idle_mark_asleep`). The gate reads `need_resched`, `RESCHED_REQUESTED`,
  the wake inbox and the run queue. A request is posted in
  `RESCHED_REQUESTED`; an elidable one then fences and skips the SGI when the
  target is idle (`is_cpu_idle`, set at each scheduling commit) and awake.
  Only the idle loop sets the flag, so an idle context outside it (CPU 0's
  boot context before its first switch) is sent the SGI.
- Elidable requests are those whose work the target sees even if it leaves
  idle instead of reaching its gate check:
  - a thread `place` just queued under the target's run-queue lock
    (`rq::kick_queued`): the selection that clears `is_cpu_idle` holds that
    lock, so it sees the thread, or the waker reads the CPU busy;
  - a wake inbox entry (`kick_wake_inbox`, used by I/O completion interrupts
    and held wakes): a CPU leaving idle fences and checks its own inbox, and
    sends itself the SGI if an entry is pending (`note_cpu_left_idle`).
  Other requests (an owed pass, the global-lock paths) are sent as before.
- After returning from a thread, the idle loop polls the gate for up to 50 us
  with interrupts enabled before it waits (`idle_poll_for_work`).
- `/proc/stat` on ARM64 reports `resched_sgi_sent`,
  `resched_sgi_to_sleeping_idle`, `resched_sgi_elided`, `resched_sgi_self`,
  `idle_polls`, `idle_poll_hits` and `idle_poll_first_hits`.
- Test: `tests/resched_sgi_elision_test.py` compiles the section, with
  `set_cpu_idle` and `is_cpu_idle`, against a store-buffer memory model with
  the run-queue lock as a word whose release waits in the holder's buffer. In
  each explored schedule a queued, inbox or other wake to an idle CPU that
  stays idle or leaves idle must end with the thread run or an SGI pending
  (4 of 4 scenarios pass); five seeded mutations are each caught (5 of 5).

### How the design got here

Each step was measured with a profile sitting of compile.yes-dev-box,
disk.create and network.tcp-host-to-guest, reading the counters above.

1. A poll-only flag (set while the idle loop polled) elided 5 of 3,909 SGIs
   on yes-dev-box. Diagnostic counters at 7efe10771 showed why: 1,608 of
   3,581 SGIs went to a CPU that had selected its idle thread but was not
   polling yet, and 1,605 of 2,079 poll hits found their work on the first
   check.
2. Eliding to any idle, awake CPU, with a self-SGI whenever `RESCHED_REQUESTED`
   was set as a CPU left idle, elided 1,110 requests but sent 669 self-SGIs:
   a queued wake posts its request after the pass that serves it has started.
3. Restricting elision to queued wakes removed the self-SGIs; adding inbox
   wakes with an inbox check on leaving idle brought them back to 2.

## Deviations from the brief

- A busy target still receives the SGI on wake, because the existing
  wake-preempts rule is what "must preempt" means here and changing that rule
  is a scheduling-policy change beyond this brief.
- x86_64 keeps its broadcast to idle CPUs, because x86 evidence comes only from
  the metal loop and this round measures on ARM64 QEMU.
- The polling idle uses a fixed 50 us window and polls only after the CPU has
  run a thread, so an idle CPU with no traffic still sleeps in WFI.
- The flag the idle loop checks before WFI is `IDLE_AWAKE` paired with the
  existing `RESCHED_REQUESTED` slot, rather than a new need-resched word,
  because the gate already reads `RESCHED_REQUESTED` and a request that posts
  there and skips the SGI needs only the awake bit to be safe.
- Only requests whose work the target sees on leaving idle are elided (queued
  wakes and wake inbox entries), because an owed pass or a global-lock request
  has no such order and eliding it can leave the work behind a busy CPU.
