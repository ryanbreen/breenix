# Wake policy (futex economy and reschedule SGIs)

Branch `sched/wake-policy-20261206`. Two changes: pthread condition variables
make a futex wake only when a thread waits, and ARM64 sends a reschedule SGI
only to the CPU that must act on it, eliding the SGI when that CPU is polling.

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

- The run-queue wake path already sent one SGI to the woken thread's CPU.
  The paths still under the global lock (spawn, deferred requeue, the
  pending-next handoff, and unblock, signal and child exit when the run queues
  are not live) broadcast to idle CPUs; they now send one SGI toward the
  queue's CPU (`send_resched_ipi_toward`).
- The flag the idle loop checks before WFI is the existing
  `RESCHED_REQUESTED` slot plus `need_resched` and the wake inbox
  (`idle_gate_state`). A CPU that has come back from running a thread polls
  those for up to 50 us with interrupts enabled (`idle_poll_for_work`), with
  `IDLE_POLLING` set. A sender posts the request, fences, and skips the SGI
  when the target is polling. The poll exit clears the flag and fences before
  the masked check that precedes WFI, so either the sender sees the poll
  closed and sends, or the poll's last check sees the request.
- The SGI targets one CPU by affinity in ICC_SGI1R_EL1 (`gic::send_sgi`), per
  the GICv3 architecture specification's target-list routing, with the
  routing-mode bit (IRM) clear rather than the all-but-self mode.
- Test: `tests/resched_sgi_elision_test.py` compiles the sender and poll
  against a store-buffer memory model and checks, in each explored schedule,
  that a wake to a polling or waiting idle CPU leaves the thread run or an SGI
  pending (2 of 2 scenarios pass); three seeded mutations (each fence removed,
  the interrupt-entry clear removed) are each caught (3 of 3).

## Deviations from the brief

- A busy target still receives the SGI on wake, because the existing
  wake-preempts rule is what "must preempt" means here and changing that rule
  is a scheduling-policy change beyond this brief.
- x86_64 keeps its broadcast to idle CPUs, because x86 evidence comes only from
  the metal loop and this round measures on ARM64 QEMU.
- The polling idle uses a fixed 50 us window and polls only after the CPU has
  run a thread, so an idle CPU with no traffic still sleeps in WFI.
