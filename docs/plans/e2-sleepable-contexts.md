# E2: sleepable contexts — design and PR plan

Ruling DEV-37(2), from the toy-OS audit's R4 and the virtual-memory part of R12 (theme T1). Written
2026-11-27 against `origin/main` at f52fd83c. This is a design document. It changes no code, and E2 starts
coding only after it merges (DEV-37(2)).

E2's finish line: every syscall and kernel worker runs in a task context that may sleep. Interrupts are
masked only around bounded sections. Every blocking primitive goes through one park contract with an atomic
check-and-park. Page faults can sleep and restart without PROCESS_MANAGER. Block I/O has one caller rule.
BreenFS does no device wait while holding its mount lock. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

## 0. Provenance

Clean room (O6, DEV-34(5), DEV-36(2)). The waitqueue (assessment area A1) is SUBSTANTIVE. For it, this
design used only brief B1 (`docs/cleanroom/derivation-assessment.md`, Part B), the public signatures of
`kernel/src/task/waitqueue.rs` (its `pub` lines) and its callers. It did not read that file's function
bodies, the bodies of `block_current_for_io_publish`, `block_current_for_io_with_timeout` or
`wake_waitqueue_thread` in `kernel/src/task/scheduler.rs`, the `planning/f32*` documents, or Part A of
the assessment. Everything else here comes from:

- our own code, which was read freely apart from the bodies listed above;
- the Intel 64 and IA-32 SDM and the Arm Architecture Reference Manual;
- the AHCI 1.3.1 specification and POSIX.1-2017;
- the textbooks and papers listed in §13.

No other operating system's source was read. The audit, its sched/SMP lane findings
(`~/Library/Caches/fastr-rollout/2026-11-27/toy-os-audit/sched-smp-findings.md`) and rulings DEV-23 to
DEV-37 set the scope.

## 1. What the code does today

### 1.1 Syscall entry

- **x86-64.** Both the SYSCALL path (FMASK clears IF) and the INT 0x80 path (`cli`,
  `kernel/src/syscall/entry.asm:17-43`) enter Rust with interrupts masked. `rust_syscall_handler` takes a
  preemption level first (`kernel/src/syscall/handler.rs:189`) and drops it as the last step of the
  return path (`handler.rs:627`). Interrupts stay masked for the whole syscall unless the code unmasks them
  itself. Fork does this for its page-table copy, still under the brake
  (`kernel/src/syscall/handlers.rs:1697-1707`).
- **ARM64.** Entry unmasks IRQ and FIQ once the frame is saved
  (`kernel/src/arch_impl/aarch64/syscall_entry.S:203`). It then takes the same syscall-wide level
  (`kernel/src/arch_impl/aarch64/syscall_entry.rs:101`, released at `:247`).
- **Where the count lives.** The preemption count is per CPU (`kernel/src/per_cpu.rs:1026-1108`). A
  syscall that sleeps must drop its level before it switches and take it back afterwards. Each blocking
  primitive does that arithmetic itself (§1.2).
- **Kill handling.** This no longer depends on the brake: `KillCustody::enter_syscall`
  (`kernel/src/task/thread.rs:1278-1300`) keeps SIGKILL out of a running syscall on its own. E2 keeps it. E2.10a replaces only its kill-claimed
  wait, which does level arithmetic, with a park (§4.4).

### 1.2 Each blocking primitive guesses whether its caller may sleep

| Primitive | Its predicate | What it does when the answer is no |
|---|---|---|
| AHCI port admission | `can_park_for_port_io`: a current non-idle thread, outside interrupt context, at most one preemption level, and the ARM64 timer running (`kernel/src/drivers/ahci/mod.rs:427-436`) | x86 returns `CannotPark` (`:474`). ARM64 spins with `yield` (`:477`). A caller at level 0 first *adds* a level so the wait can remove one (`:487-490`) |
| AHCI completion mode | `scheduler_sleep_ready` and the poller test (`mod.rs:1228-1248`, `:1985-1986`) | Polls |
| `Completion` wait | `syscall_sleep_path_available` (count > 0 means "a syscall") and `idle_halt_wait_available` (`kernel/src/task/completion.rs:150-179`) | Polls, or halts as idle (`:190-260`) |
| BreenFS `MountLock` | `can_sleep` (`kernel/src/fs/breenfs/mount_lock.rs:222-238`) | Spins for good (`:136-138`) |
| BreenFS preemption points | `can_yield`: count exactly 1 (`kernel/src/fs/breenfs/preempt.rs:26-34`) | Does not yield |
| Syscall prepared waits | `release_preempt`: "a level is held" (`kernel/src/syscall/blocking_io.rs:40-41`) | Sleeps without releasing a level |
| ext2 lock park (#728) | Its own conditions (`kernel/src/fs/ext2/mod.rs:1580`, `:1677`) | Spins |
| Wait-loop halt | `arch_halt_while_blocked`: count 0 (`kernel/src/lib.rs:630-700`) | Halts or WFIs as the current thread and keeps the CPU |

Identical storage work can therefore succeed, park, poll or fail depending on who is asking. DEV-24 was
the result: init, at preemption level 2, was refused while `breenfs-commit` owned port 0, and the box came
up with no `/sbin/init`. #3228 moved the x86 init load into a kthread (`kernel/src/main.rs:2140`). ARM64
boot still holds a level from `kernel_main` (`kernel/src/main_aarch64.rs:1277`) until init is launched,
and the AHCI comment at `mod.rs:424-426` says this is why ARM64 has to poll. Two more ARM64 boot paths
read storage at a level:

- the production fallbacks run on the boot continuation after SMP bring-up: a late `read_init_from_ext2`
  and `run_userspace_from_disk("init_shell")` (`main_aarch64.rs:2039-2109`), and PID 1 is then launched
  from that context rather than through the scheduler;
- the testing profile's `test-loader` kthread takes a level on purpose across its ELF reads
  (`main_aarch64.rs:2138-2154`), so that the test processes it creates cannot take its CPU between
  binaries. Its reads park today because the AHCI and completion predicates accept one level.

### 1.3 Page faults

- Faults find their process by a linear scan on the page-table root
  (`kernel/src/memory/anon_map.rs:45`, `:71`; `kernel/src/memory/file_map.rs:2304`, `:2312`), under
  PROCESS_MANAGER.
- The fault paths take that lock through a bounded poll. When the poll runs out they report the fault
  `Resolved`, and the instruction faults again (`kernel/src/interrupts.rs:884-901`, `:980`). That is the
  audit's T8 "failure becomes success" pattern.
- A fault while a fork copies the address space also returns `Resolved` and faults again
  (`anon_map.rs:34-36`).
- File faults never do I/O, by rule (`file_map.rs:9-14`, `:27-30`). That is why mmap reads the whole range
  before it returns (R6). <!-- claim-lint:ok: states the rule in kernel/src/memory/file_map.rs at f52fd83c. -->
- Signal frames are written under PROCESS_MANAGER with interrupts masked (`file_map.rs:23-24`).
- The x86 #PF handler runs on the faulting thread's own kernel stack, not an IST stack
  (`interrupts.rs:122-133`). So a fault can sleep without moving its frame.

### 1.4 BreenFS

A mount has one `MountLock<MountState>` (`kernel/src/fs/breenfs/vfs.rs:291`). Its holder reads nodes and
data through the buffer cache, and sleeps on device reads while holding it (`mount_lock.rs:1-9`). Every
getattr, lookup, open, readdir and read takes that lock (audit R10). A contender that cannot sleep spins
for good (`mount_lock.rs:136-138`). `vfs.rs:4945` turns an AHCI `CannotPark` into `EAGAIN` for userspace. <!-- claim-lint:ok: read from kernel/src/fs/breenfs/mount_lock.rs at f52fd83c. -->

### 1.5 What already holds and stays

- **`KillCustody`.** Kill custody is already separate from the lock depth (`thread.rs:1253-1300`).
- **Durable interrupt wakes (R17, #3238).** Each task has a preallocated wake node and a pending bit, and
  wakes publish to the owner CPU's inbox. `isr_unblock_for_io` stays the interrupt-context wake. The new
  event queue calls it (B1 "What it replaces").
- **Two existing orderings.** The completion token's publication and recheck, and `IrqSafeMutex`'s rule of
  unlocking before it restores the interrupt state (`kernel/src/irq_safe_mutex.rs:1-10`). The sched lane
  rated both sound.
- **x86 run-queue ownership.** Owner-local run-queue locks with remote try-lock and revalidation. E9
  generalises them, and E2 does not touch them.

## 2. Invariants E2 establishes

Each invariant is checked by a deterministic test named in §9.

- **I1, explicit sleepability.** One function decides whether the current context may park (§3.1). No
  primitive computes its own answer.
- **I2, atomic check-and-park.** A waiter evaluates its condition and publishes its parking state in one
  critical section with respect to the queue's wakers (B1 requirements 1-2).
- **I3, switches happen at depth 0.** A context switch out of a task happens only when that task's
  preemption depth equals its baseline (§3.2). The scheduler's own lock hand-off is the one exception.
- **I4, preemption never commits a sleep.** If a task is preempted after publishing a parking state but
  before committing it, it stays runnable. Only the park itself dequeues it (§3.5). <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **I5, no silent success.** A wait that cannot happen returns an explicit error. It never returns zeros,
  `Resolved`, `EAGAIN` or a polled success standing in for a sleep. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **I6, faults are off PROCESS_MANAGER.** A page fault reaches its address space directly and takes only
  that address space's locks (§5).
- **I7, no device wait under a filesystem-wide lock.** BreenFS submits and waits for device requests with
  no `MountLock` held. The exceptions are a mount that has not been published yet and the commit workers'
  `PublishToken`, which is not a `MountLock` and which no foreground operation takes (§7.3a). Until E5,
  ruling DEV-53(2) adds a named list of tree-edit paths, the I7 exception list under E2.5 below, which
  may only shrink.
- **I8, polling only at early boot.** A caller polls only while it holds the early-boot I/O token, which
  stops being issued when the scheduler first dispatches (§6). A device with no usable interrupt still has
  a poller thread, but that thread is the device's completion source. It is not a mode the caller picks.

## 3. The park contract

### 3.1 Contexts

```
enum ParkContext {
    Sleepable,                // may park
    Atomic(AtomicReason),     // must not park; a park here is a contract violation
    EarlyBoot,                // no scheduler yet; only the early-boot I/O token may poll
}
enum AtomicReason { HardIrq, SoftIrq, Nmi, Idle, NoThread, LocksHeld(u8), IrqsMasked }
```

`park::context()` is the only implementation of this decision. Its inputs are:

- whether a current thread exists, and whether it is idle;
- the HARDIRQ, SOFTIRQ and NMI fields;
- the CPU's preemption depth against the thread's baseline (§3.2);
- the interrupt mask against the baseline's mask;
- whether the scheduler has started dispatching.

It replaces the eight predicates in §1.2. Callers name what they need: `park::wait*` for a sleep, and
`park::require_sleepable()` for code that is about to do something that may sleep, such as block I/O or a
user copy that can fault. A violation writes a fixed-size receipt (the site's return address, the reason,
the thread ID and the depth) into a per-CPU ring, and the call returns an error. Diagnostics stay on in
every build and are written out only when something fails (operator, 2026-11-05). The receipt never
substitutes polling for the sleep. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 3.2 Depth and baseline

Until §4.4 removes the syscall brake, a syscall that still carries it legitimately holds one level. Today
that is inferred from "count == 1" or "count > 0", which also matches a kthread holding one spin lock. E2
records it instead. Each thread gets `park_baseline: u8` and `baseline_irqs_masked: bool`:

- syscall entry sets the baseline to 1 for a braked class and 0 for a preemptible one (§4.4);
- kthreads and workers run with baseline 0;
- a kthread that needs a syscall's shape, holding its CPU except while it sleeps, takes a
  `park::Braked` guard. The guard raises the depth and the baseline together by one, and dropping it
  lowers both. A park inside the guard releases that level as it does for a braked syscall. The ARM64
  `test-loader` pin (§1.2) becomes this guard in E2.4. Without it, the loader's reads would be
  `LocksHeld(1)` at baseline 0 and would fail;
- the mask flag is true for an x86 syscall until §4.3.

`LocksHeld(n)` means the depth exceeds the baseline by n. A park releases exactly the baseline before it
switches and restores it after (B1 requirement 9). Callers do no further arithmetic. The "add a level so
the wait can remove one" step (`ahci/mod.rs:487`, `mount_lock.rs:141-144`) leaves the callers.

Until E2.3, one copy of that step lives inside `park::wait`. Today's publication protocol publishes a
blocked state only at depth 1 or more. The reason is that ARM64's interrupt exit switches out a thread
it sees blocked at depth 0 and leaves it off the run queue as a blocked thread (§3.5). So in E2.2 a baseline-0 caller's `park::wait`
raises one level from publishing `Parking` to its switch, and the switch releases it. E2.3 makes an
involuntary switch requeue a `Parking` thread, and deletes that internal level. Because of this,
E2.4 and E2.5, which depend only on E2.2, do not publish `Parking` at depth 0 on a scheduler that would
strand it. Because the baseline is
stored in the thread and not in the per-CPU count, it survives migration across a sleep. E9 owns the count
layout (brief B3), and E2 reaches the count only through `preempt::depth()` and guard types.

### 3.3 The protocol

The event-queue half is brief B1, rewritten in PR E2.1. The park half wraps it.

```
park::wait(queue, cond, deadline, mode) -> WaitEnd
  0. ctx = context(); if ctx != Sleepable -> receipt, return Err(NotSleepable)
  1. reserve the waiter node; failure -> return NoMemory (nothing published; B1 req. 3)
  2. seq := ++thread.wait_seq
     lock queue; if cond() -> unlock, return Condition
     link the node tagged seq; state := Parking(seq, mode, deadline); unlock   (B1 req. 1-2)
  3. commit, one scheduler transaction (the owning CPU's run-queue lock, interrupts masked):
       state is Runnable(seq, reason)      -> end reason   (a wake, signal or deadline landed first)
       deadline has passed                 -> end Timeout
       mode admits a pending signal        -> end Interrupted or Killed          (#1230 order)
       otherwise: state := Parked(seq); arm the one-shot deadline;
                  release the baseline (and E2.2's publication level, §3.2); switch out
  4. on every end, from step 2 on: unlink each node tagged seq, cancel the deadline, state := Running,
     restore the entry depth and the entry interrupt mask                         (B1 req. 6, 9)
  -> WaitEnd::{Condition, Woken, Timeout, Interrupted(EINTR | RESTART_CALL), Killed, NoMemory}
```

- **Wait identity.** `wait_seq` is a per-thread counter, distinct from the process-manager `WaitEpoch`
  that `tests/wait_epoch.rs` pins. Each node, deadline and wake carries the `seq` it was made for. Every
  end of a wait is one transition, `Parking(seq)` or `Parked(seq)` to `Runnable(seq, reason)`, made under
  the owning CPU's run-queue lock. A transition whose `seq` does not match the thread's current one, or
  that finds the thread already `Runnable` or `Running`, does nothing. So the first of wake, deadline,
  signal and kill to reach the thread wins and records its reason, and the rest are no-ops. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Arrivals before the commit.** A signal sender, the deadline and a waker all make that transition
  whether the thread is `Parking` or `Parked`. A signal sent between step 2 and step 3 is therefore seen
  either as `Runnable(seq, Interrupted)` when the commit looks, or by the commit's own pending-signal
  check. The two orders end the same way. The same holds for a deadline that passes before the commit:
  either the commit sees it has passed, or the timer, armed in the commit, fires at once and makes the
  transition. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Rollback.** Step 4 runs on every exit after step 2, including `Condition` from step 2 itself and the
  ends from step 3 that never switched. It restores the entry depth and the entry interrupt mask, not
  merely the baseline, so a caller that entered with interrupts masked (an x86 syscall until §4.3) leaves
  with them masked. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Assertions.** In testing builds, the commit and each transition write a receipt if they find a
  state other than the ones above for their `seq`. They sit at the scheduler boundary, in the run-queue
  code, not in the callers.

- **Wakers.** A waker makes the condition true with a release store, then takes the queue lock. There
  are three kinds, and each keeps its own lock order (B1 requirement 5):
  - *Task context.* It hands each chosen node to the scheduler, which makes the transition to
    `Runnable`. It unlinks the node only after the scheduler has accepted the wake (B1 requirement 7).
  - *Deferred.* For callers that hold the process manager or otherwise may not enter the scheduler lock,
    such as BreenFS's commit signal (`kernel/src/fs/breenfs/commit_signal.rs:33-36`) and the 19
    `wake_up_deferred` sites B1 counts. It takes the queue lock, selects the nodes, and hands each one's
    TID to the durable per-task inbox (R17), the same transport `isr_unblock_for_io` uses. It never takes
    the scheduler lock. The owner CPU's inbox drain makes the transition. It is not routed through the
    task-context waker. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - *Hard IRQ.* It try-locks the queue. On success it selects the nodes and hands their TIDs to
    `isr_unblock_for_io` (B1 requirement 4). On failure it has selected nobody, so it has no TID to hand
    over. Instead it adds its count to the queue's `irq_wakes_owed` counter, then tries the lock once
    more. Every queue unlock reads `irq_wakes_owed` after releasing the lock and, if the count is non-zero,
    takes it and performs those wakes as a task-context waker. The counter's store and the unlocker's load
    are the §3.4 store-buffering shape, so both sides use `park::announce` and `park::should_wake`. The
    task that holds the lock when the try-lock fails therefore owns the retry. The obligation lives in the
    queue, not in a per-driver fallback. B1's try-lock contract, "wake up to `max` or leave the queue
    unchanged", still holds: the queue's links are unchanged, and only the counter moves. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

  The GPU interrupt's second wake path, a direct wake of its reaper thread after the try-lock
  (`kernel/src/gpu/mod.rs:2731-2735`), exists because a failed try-lock wakes no waiter today. E2.1 keeps it
  until its own tests show the owed-wake counter covers that case, then removes it in a separate commit.
  The run-queue lock in step 3 is the owner-local run-queue lock on x86 and, until E9, the global
  `SCHEDULER` lock on ARM64 (audit R18).
- **Waiting on several queues.** `park::wait_any` takes one `seq` for the whole wait. It registers a node
  tagged `seq` on each of its queues, checking that queue's condition under that queue's lock, and
  publishes `Parking(seq)` once. It then runs the same step 3 once and the same step 4, which unlinks
  every node tagged `seq`. A wake through any one queue makes the transition, and wakes through the
  others find it made. It is the `add_waiter` / `take_waiter` shape from B1's caller table, used by poll,
  select, epoll and the GPU and console multi-waits. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Timeouts.** A timeout and a wake race to make the transition. Whichever makes it first records the
  end reason, so the wait ends once (B1 requirement 8).
- **Signals and kill.** An `Interruptible` wait ends on any pending unblocked signal. A `Killable` wait ends
  only on SIGKILL. An `Uninterruptible` wait ends only on its condition or its deadline. Kill delivery stays
  with `KillCustody`.

### 3.4 Memory ordering

The queue lock carries the waker-before-waiter ordering. The lock's acquire and release order the
condition store and the waiter's load, on x86 under the SDM's memory-ordering rules and on Arm under the
Arm ARM B2 memory model.

Some wakers skip the lock when nobody is waiting, as `MountLock::release` does
(`mount_lock.rs:116-125`). That shape is the store-buffering litmus test:

- the waker stores the condition and then loads the waiter count;
- the waiter stores the count and then loads the condition.

Both sides need a full barrier between their store and their load. x86-TSO lets a load pass an older store
to a different location, so x86 needs a locked instruction or MFENCE. Arm needs `DMB ISH`. Today
`MountLock` gets this from `SeqCst`. The contract gives one helper, `park::announce` with
`park::should_wake`, which carries the barrier on both architectures, so no caller places it by hand.

### 3.5 Parking and parked (invariant I4)

- **Today.** ARM64's interrupt exit switches out a thread whose state is blocked at depth 0, whether or not
  that thread has reached its own switch (`kernel/src/arch_impl/aarch64/context_switch.rs:5405-5420`). A
  spin lock taken between publishing and committing is then held by a thread that may never run again
  (#1163, repaired case by case in #1155). x86's `can_schedule` leaves BlockedOnIO out for a related
  reason (`kernel/src/interrupts/context_switch.rs:243-281`). <!-- claim-lint:ok: read from kernel/src/arch_impl/aarch64/context_switch.rs at f52fd83c. -->
- **Under E2.** `Parking` is a published but uncommitted state. An involuntary switch out of a `Parking`
  thread treats it as runnable and requeues it. A wake that lands meanwhile turns it into `Runnable` and
  `Woken`. Only the commit, step 3 of §3.3, dequeues the thread.
- **Halting as current.** Halting or WFI-ing as the current thread survives only in idle, in the early-boot
  polled path and in x86's existing "pinned here and nothing else is queued" case
  (`kernel/src/lib.rs:638-644`). That case is equivalent to running idle. Non-preemptible callers of
  `arch_halt_while_blocked` become contract violations. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

## 4. Sleepable syscalls and workers

### 4.1 Lock types

| Type | Acquire does | For |
|---|---|---|
| `sync::SpinLock<T>` | Raises preemption depth, then spins | Short sections not taken in hard IRQ |
| `sync::IrqSpinLock<T>` | Masks local interrupts, raises depth, spins; releases before restoring the mask (today's `IrqSafeMutex` ordering) | Sections shared with hard IRQ |
| `sync::SleepLock<T>`, `sync::SleepRwLock<T>` | Parks on contention through `park::wait`; holding one does not raise depth | Sections that may block: filesystem state, the address-space mapping lock |

Raw `spin::Mutex` and `spin::RwLock` do not change the preemption depth. They appear in 126 files under
`kernel/src` (233 references at f52fd83c; `IrqSafeMutex` appears in 31 files). Under the brake this hides a
hazard: a kthread at depth 0 holding a raw lock can be preempted while another task spins on it on the same
CPU (the single-CPU x86 deadlock found in #1394). Once the brake goes, the same hazard reaches syscalls.
E2.6 makes the three types above the only kernel locks.

### 4.2 The lock validator

Testing builds give each lock a class (its static, or its type's field) and record two things in fixed
tables:

- whether the class has been taken in hard IRQ, and whether it has been taken with interrupts enabled;
- each held-to-acquired edge between classes.

A class taken both in hard IRQ and with interrupts enabled raises a receipt. So does an edge that closes a
cycle (ordered resources: Havender 1968; OSTEP "Common Concurrency Problems"). So does a `SpinLock` or
`IrqSpinLock` held across `park::wait`. The tables are preallocated and the checks allocate nothing. This
is our own design. The validator's logic is pure and gets host tests. In the kernel it runs wherever a
testing kernel runs, including the program's final suite run (DEV-30(2)). <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 4.3 x86 syscalls run with interrupts enabled

ARM64 syscalls already run with interrupts unmasked, so common code reached from syscalls is already exposed
to its own ISRs. The remaining risk is x86-only: x86 ISRs and the locks they share with syscall paths. That
covers:

- the LAPIC timer, the reschedule IPI and the TLB-shootdown NMI;
- AHCI, e1000, BCM5720, xHCI, the serial ports and PS/2 on x86;
- the virtio PCI devices and the GT 710.

E2.7 takes its inventory by reading the code. It lists each x86 ISR's lock set and requires each of those
locks to be an `IrqSpinLock`. A structure test pins the list. Then the Rust handler enables interrupts once
custody is open: frame saved, custody opened, interrupts enabled. The exit sequence in `entry.asm`
(`:117` onward) already masks them before the reschedule check and the register restore, and does not
change. Fork's explicit unmask (`handlers.rs:1703-1707`) is then redundant and goes.

This lands while the brake is still held, so preemption semantics do not change. The risk it retires is
the whole-syscall interrupt blackout on x86:

- device interrupt latency is no longer bounded by the longest syscall;
- the TLB shootdown no longer depends on NMIs because CPUs spin with IF clear in syscalls;
- E9 can later move it to ordinary IPIs (R19).

### 4.4 Removing the brake, one class at a time

A per-syscall attribute table marks each syscall `Braked` or `Preemptible`. Entry raises the level only for
`Braked` syscalls and sets the thread's baseline to match (§3.2). Classes that have not been converted keep
today's behaviour exactly, so each stage stands on its own. A class converts when four things hold:

1. its handlers reach only `sync::` locks (E2.6);
2. its per-CPU reads sit inside a `CpuPin` guard (§4.5);
3. its user copies run in sleepable context or use the nofault copy;
4. it holds no `SpinLock` across a call that may park, which the validator checks.

**Shared entry.** Both architectures call `KillCustody::enter_syscall` at entry for every class. Its
kill-claimed path waits by dropping a level and taking it back (`kernel/src/task/thread.rs:1287-1299`).
A preemptible entry reaches it at depth 0, where that release would underflow. So 10a replaces the loop
with a park: the thread waits on its own custody word, in `Uninterruptible` mode, with the condition
"the claim is withdrawn". The code that withdraws a claim wakes it. A termination finds it parked and
owning nothing, as today's loop leaves it, and switches it away. `park::wait` releases exactly the entry's baseline,
1 for a braked class and 0 for a preemptible one, so custody does no arithmetic and behaves the same for
both classes. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

**Every dispatch arm has a class.** The table is keyed by the dispatchers' `SyscallNumber` arms on both
architectures, not by a hand list. A structure test fails if any arm, x86 or ARM64, has no entry. An arm
whose blocking depends on its arguments is classed by the most blocking form it can take. getrandom
blocks until the pool is ready unless `GRND_NONBLOCK` or `GRND_INSECURE` is set
(`kernel/src/syscall/random.rs:37-44`), so it goes with the waits in class c as a whole. No per-argument
classifier is added. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

Order, least risk first:

- **a. Leaf syscalls:** getpid, gettid, getppid, clock and time reads, and uname: handlers that cannot
  wait for any arguments. They exercise the mechanism first on both architectures.
- **b. File and pipe I/O:** read, write, pread, pwrite, lseek, readv, writev, fsync, getdents, the stat
  family, open, close, pipes and FIFOs.
- **c. Waits:** sockets, poll, select, epoll, futex, nanosleep, clock_nanosleep, the SysV and POSIX IPC
  waits, TTY and PTY, and getrandom.
- **d. Memory:** mmap, munmap, mprotect, brk, madvise and mlock. These follow E2.8 and E2.9, because they
  take the address-space lock.
- **e. Process:** fork, clone, execve, exit, exit_group, wait4, waitid, kill and the signal syscalls. These
  touch PROCESS_MANAGER and the stop and signal machinery.
- **f. The rest.** Each arm still `Braked` after e, which the structure test lists: ioctl and its device
  handlers, mount, umount2, sync, statfs, truncate and ftruncate, and any other arm with no class above.
  These go last, after their handlers are read one by one.

E2.11 starts only when the `Braked` set is empty, which the structure test checks. It then deletes the
`Braked` class, the entry increment, `park_baseline` and the `park::Braked` guard (§3.2, §6). Both
syscall entries run at depth 0.

### 4.5 Per-CPU state across preemption

Once a syscall can be preempted, a CPU index read before a preemption point can be stale after it. Outside
`kernel/src/task`, `kernel/src/arch_impl` and the interrupt handlers, `cpu_id()` is called 9 times in 6
files under `syscall/`, `fs/`, `ipc/`, `net/`, `socket/`, `memory/`, `process/` and `block/`. The
user-copy nofault flag is one of them: `NOFAULT` is indexed by CPU (`kernel/src/syscall/userptr.rs:292`,
`:302`, `:314`). Each of those reads either moves into a `CpuPin` guard, which raises depth for its scope,
or becomes per-thread state. The nofault flag becomes per-thread, because the copy it covers may now
migrate. A structure test pins the remaining unguarded sites with an allowlist that shrinks to zero. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

`cpu_id()` is not the only per-CPU read. The audit covers each per-CPU accessor (GS-relative loads on
x86, `tpidr_el1` loads on ARM64) reached from a converted syscall, including the shared entry and return
code in `syscall/handler.rs` and `arch_impl/aarch64/syscall_entry.rs`, which the directory list above
leaves out. The worst of these is on the x86 return path:

- `rust_syscall_handler` reads this CPU's kernel stack top and then, inside `gdt::set_tss_rsp0`, this
  CPU's TSS pointer, and writes RSP0 through it (`handler.rs:616-621`, and `:310-313` on the sigreturn
  arm; `gdt.rs:253-260`). This runs before `entry.asm` masks interrupts (`:117`).
- Once the syscall is preemptible, it can migrate between loading the TSS pointer and the write. The old
  CPU's RSP0 then points at this thread's kernel stack, and the next user-to-kernel entry on that CPU,
  made by whichever thread runs there, pushes its frame onto this thread's stack.
- Dispatch already sets RSP0 for the thread it switches in (`per_cpu::update_tss_rsp0` at
  `interrupts/context_switch.rs:1037`, `:1277` and `:1354`).

So E2.10a deletes both syscall-return TSS writes, in its Tier-1 commit, before the first class converts.
If its code reading finds a path where only the syscall return sets RSP0, that write moves after the
exit `cli`, where nothing can preempt it. The same audit covers `irq_log::flush_local_try()` on that
return path (`handler.rs:624`). <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 4.6 What stays masked

These sections keep interrupts masked, each bounded by code that does no waiting:

- exception and syscall frame save and restore;
- the exit path from the reschedule check to `iretq`, `sysret` or `eret`;
- `IrqSpinLock` sections;
- the scheduler's switch transaction;
- the idle halt or WFI with its masked recheck (B1 requirement 11);
- the early-boot polled loop.

`softirq` processing on the last preemption release (`per_cpu.rs:1098`) keeps its current behaviour.
Brief B3 redesigns it in E9.

## 5. Restartable sleeping faults and the address space

### 5.1 The address-space object

This is the R12 part that E8 does not cover. E2.8 moves each process's page-table root, VMAs, `brk` and
mmap bookkeeping, and its file-mapping bindings out of the `Process` row (`kernel/src/process/process.rs`,
fields `page_table`, `vmas`, `heap_*`, `mmap_*`) into `Arc<AddressSpace>`.

- **Ownership.** CLONE_VM siblings share one `AddressSpace`. Today they reach it through `inherited_cr3`
  and a scan for the owner row.
- **Direct reference.** Each thread holds an `Arc<AddressSpace>`. It is set before the thread first runs
  (fork, clone, spawn) and replaced only by that thread's own exec commit, so the thread reads it without
  a lock. The `Process` row keeps a reference for teardown and /proc.
- **The mapping lock.** Each `AddressSpace` has a `SleepRwLock` over its VMA set and mapping metadata.
  Faults and /proc readers take it shared. mmap, munmap, mprotect, brk, the exec teardown and the fork
  copy take it exclusive.
- **The page-table lock.** Each `AddressSpace` also has a `SpinLock` over installing and changing its page
  table entries, so shared-mode faults on different pages proceed in parallel.
- **Lock order:** filesystem locks, then the mapping lock, then the page-table lock, then the VNode table,
  then `MapState`, then the frame ledger and allocator. PROCESS_MANAGER is never acquired while the mapping
  lock is held, and never held while acquiring it, because a sleeping lock cannot be taken under a spin
  lock. Exec builds the new address space outside PROCESS_MANAGER, swaps pointers under it and tears the
  old one down after releasing it. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Fork.** The fork copy takes the parent's mapping lock exclusive. From E2.9, a parent thread that
  faults during the copy sleeps until the copy ends, where today it faults again and again
  (`kernel/src/memory/fork_copy.rs`, `anon_map.rs:34`).
- **No sleeping in E2.8.** E2.8 changes which locks a fault takes, not whether it may sleep. Its faults
  take the mapping lock shared with a try-acquire and the page-table lock as a spin lock. On contention
  they keep today's behaviour, a bounded retry and then a refault. E2.9 replaces that with a park, once
  the exception paths can resume a thread that slept (§5.2).
- **Signal frames.** Delivery stops writing frames under PROCESS_MANAGER. The PROCESS_MANAGER section
  chooses the signal and records the disposition in the thread. Today the frame is written from two
  places: the syscall return and the return from an interrupt or exception taken in user mode
  (`kernel/src/interrupts/context_switch.rs:318-323`; `kernel/src/arch_impl/aarch64/context_switch.rs:5415-5422`).
  The second runs in the interrupt's atomic context, and moving the write out of PROCESS_MANAGER does
  not change that. So the change is staged:
  - in E2.8, both places write the frame outside PROCESS_MANAGER, in the context each runs in today,
    with the nofault copy. A copy that would need to wait keeps today's failure handling;
  - in E2.9, the interrupt- and exception-return paths stop writing frames. When one of them finds work
    owed to the thread before it reaches user mode (a signal frame today), it sets the thread's
    `user_work` flag and, after the interrupt's own work and its EOI, runs a task-context continuation
    on the thread's own kernel stack: depth at the thread's baseline, interrupts enabled. The
    continuation writes the frame, may fault, sleep and restart, and then takes the normal masked exit,
    which rechecks `user_work`. The syscall return reaches the same continuation, so only one path
    writes frames.

E8 keeps everything else in R12 and R25: the VMA tree, mremap, real vfork and posix_spawn, sharded PID
lookup, and fd tables off PROCESS_MANAGER. E8 starts from this object and does not need to create it.

### 5.2 The fault protocol

Both #PF on x86 and a data or instruction abort on Arm are fault-class exceptions. The saved instruction
pointer (RIP on x86 per the SDM's exception classes and Interrupt 14; ELR_EL1 on Arm per the Arm ARM's
exception entry) names the faulting instruction. Returning from the handler without changing it
re-executes the access. E2 uses that for restart:

```
fault(addr, access):
  re-enable interrupts if the interrupted context had them enabled   (x86 gate cleared IF; Arm masked DAIF)
  as = current thread's AddressSpace                                (no PROCESS_MANAGER, no root scan)
  ctx = park::context()
  take as.mapping shared: Sleepable -> park on contention; Atomic -> try once, else take the nofault exit
  look up the VMA, check access, find or allocate the page:
    resolved          -> take as.pt; recheck that the PTE is still the one the lookup saw;
                         install, or leave the other fault's entry; return (the access re-executes)
    must wait for X   -> take a reference to X and read X.seq, both under as.mapping;
                         drop as.mapping;
                         end = park::wait(X.queue, || X.seq != seen, None, Killable)
    permanent failure -> SIGSEGV or SIGBUS, or the uaccess fixup and EFAULT
  after a park, by its end:
    Condition, Woken  -> return; the access re-executes and the fault starts again from the top
    Killed            -> install nothing; a user-mode fault returns to the kill at the exit, and a
                         kernel user copy takes the uaccess fixup, so its syscall unwinds with EFAULT
    NoMemory          -> the waiter node could not be reserved: a permanent failure, as above
    NotSleepable      -> cannot follow a Sleepable check; receipt, then the nofault exit
```

- **Owned wait target.** X's reference and its sequence number are taken while the mapping lock is still
  held, so X cannot be freed and its progress cannot be missed. `park::wait` checks `X.seq != seen`
  under X's queue lock (§3.3 step 2), so a fill that completes, an exclusive holder that leaves, or an
  unmap that happens between dropping `as.mapping` and registering is seen and ends the wait at once
  as `Condition`. Each target bumps its `seq` whenever it changes: a fill completing or failing, the
  exclusive mapping lock being released, an allocation retry being worth making.
- **Memory waits.** For frame allocation, X is the E1 reclaimer's progress sequence. When E1 reports that
  reclaim cannot make progress for this request, the fault fails as permanent (SIGBUS, or EFAULT for a
  kernel copy) instead of waiting again. A request that can never be satisfied therefore ends, rather
  than looping. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

- **Wait targets.** X is one of:
  - an exclusive holder of the mapping lock (munmap, mprotect, fork copy, exec teardown);
  - a page in a filling state (E3 fills pages from the page cache; in E2 the hook is exercised by the
    mapping cache's in-flight pin from #3232);
  - frame allocation waiting for memory (E1 returns allocation failure as an error, and its reclaim
    wakes).
- **Revalidation.** A fault that slept carries no lookup result across the sleep, and it drops its
  reference to X when the wait ends. The re-executed access faults afresh and repeats the whole lookup under `as.mapping` shared:
  - the VMA that covers the address;
  - the access against the VMA's current protection;
  - the mapping's identity: the VMA's backing object and its generation, so a VMA replaced by a new
    mapping at the same address is not taken for the old one;
  - the PTE, read again under `as.pt` immediately before the install.
  An unmap, protection change, remap or exec in between is therefore seen. A counter of retries per
  fault feeds the receipts, so a livelock shows up by name. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Atomic contexts.** A kernel access to user memory from an atomic context must use the nofault copy,
  which turns any fault that would need to wait into EFAULT (`write_user_bytes_nofault` today). It never
  parks. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **The ARM64 synchronous-exception return.** Today's epilogue cannot resume a fault that unmasked
  interrupts or slept:
  - entry stores the interrupted kernel SP (`sp + 272`) in the per-CPU `user_rsp_scratch` slot
    (`kernel/src/arch_impl/aarch64/boot.S:564-579`), and an EL1 return reloads SP from that slot
    (`:668-672`);
  - an IRQ nested after the fault unmasks writes the same slot (`:736-750`), and a fault that slept may
    resume on another CPU, whose slot belongs to someone else. Either way the outer return lands on the
    wrong kernel stack;
  - the epilogue's single return sequence clears the saved SPSR's I and F bits (`:628-631`). A user-copy fault
    taken inside an interrupts-masked kernel section would come back with interrupts enabled.

  So E2.9 changes the epilogue before any fault unmasks. The return SP for an EL1 return is kept in the
  exception frame, which lives on the thread's own stack, and is reloaded from there. The per-CPU slot
  stays only for the redirect-to-idle path, which writes it on purpose. The saved SPSR is restored as
  saved. Interrupts are unmasked only where the code writes a new SPSR on purpose (the refusal and idle
  redirects at `:605-626`, which store `0x5`) and on EL0 returns, where user mode runs unmasked. This is a change to
  `boot.S`, in a commit of its own. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **What goes away:** `FaultManagerUnavailable::Busy` returning `Resolved` (`interrupts.rs:980`), the
  `HeldHere` direct paths, and `find_process_by_cr3*` on the fault path.

E3's lazy mmap, readahead and fault-around build on this protocol. E2 makes faults *able* to sleep. It
does not make mmap lazy, so the 157,671x `memory.driver-mmap` ratio (§10) stays until E3.

## 6. Block I/O: one caller rule (DEV-24)

- **The rule.** Block I/O requires `ParkContext::Sleepable` or the early-boot token. `begin_port_io` takes
  an `IoContext` argument, obtained from `park::require_sleepable()` or from `EarlyBootIo`. A busy port
  always parks. `AhciReadError::CannotPark`, the ARM64 `yield` loop, the level arithmetic and the
  `EAGAIN` mapping in `vfs.rs:4945` (and its host-test expectations in
  `tools/breenfs-host-tests/src/metadata_failure.rs:109` and
  `tools/vfs-host-tests/src/trait_adapter.rs:53`) all go. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Atomic callers.** An atomic caller is a contract violation. It gets a receipt and
  `BlockError::NotSleepable`, which surfaces as EIO, never as success. A caller that truly runs atomically
  defers its I/O to a worker. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **The early-boot path.** `kernel_main` mints the `EarlyBootIo` token once, before the scheduler first
  dispatches, and revokes it at that point. While it holds the token, the boot thread owns the controller
  exclusively: it asserts the port has no owner, issues one command at a time, polls the port's
  command-issue and interrupt-status registers (AHCI 1.3.1, PxCI and PxIS) against a deadline, and returns
  `Timeout` when the deadline passes. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Boot order.** The boot thread reads no storage after the scheduler first dispatches. On x86 the
  first dispatch comes at `start_application_processors`, before the mounts, so E2.4x (ruling DEV-48,
  §8) moves x86's storage work onto a CPU-0 kernel thread ahead of E2.4. On ARM64 that
  takes three moves, which E2.4 makes together: <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - the production init path moves into a sleepable `init-loader` kthread, as #3228 did for x86. It
    takes the pre-loaded image if the early-boot read got one. Otherwise it does the late
    `read_init_from_ext2` and the `init_shell` fallback itself (§1.2), and it starts PID 1 through the
    scheduler. `spawn_as_current` from the boot continuation goes. The boot continuation drops its
    level and becomes CPU 0's idle loop, as the testing path already does (`main_aarch64.rs:2005-2025`);
  - the testing `test-loader` keeps its pin's purpose under a `park::Braked` guard (§3.2). E2.11 deletes
    baselines, so it also deletes this guard. The loader then creates its test processes unqueued and
    enqueues them once its reads end, which keeps them off its CPU without a level;
  - the pre-timer read of `/sbin/init` in `kernel_main` (`main_aarch64.rs:1405-1420`) stays. It runs
    before the first dispatch, so it is early-boot I/O and uses the token.

  This may also bear on the ARM64 `-smp 1` boot wedge (#617, #620), because CPU 0 stops being held
  through init. That PR's code reading has to settle whether it does. This plan makes no claim. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Completion readiness before revocation.** A sleepable caller can park only if something will
  complete its command. So the token is revoked at the first dispatch, and before that point E2.4 puts
  two things in place on both architectures: the timer is running (the ARM64 predicate checks this
  today, `ahci/mod.rs:428`), and each attached block device's completion source is armed, meaning its
  interrupt is routed and unmasked or its poller kthread exists. E2.4 reads the boot order on each
  architecture and moves whatever is late ahead of the first dispatch. At revocation it asserts
  readiness for each attached device. A device that is not ready gets a receipt naming it, and its
  requests return an error until it is ready, rather than polling. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Completion mode.** The mode collapses to one question: does the device raise a usable interrupt? If
  it does, the waiter parks on its `Completion`. If it does not (VMware ARM64 with no GICv2m), the CPU's
  poller kthread completes the command (`mod.rs:1382-1400`) and the waiter still parks. The caller's
  context no longer picks the mode. `Completion`'s own context-selected branches (`completion.rs:150-260`)
  reduce to park, plus the early-boot poll.
- **Other drivers.** virtio-blk (PCI and MMIO), NVMe and the virtio-sound and GPU waits move to the same
  contract in that PR. E4 later replaces slot-0 queueing with request-owned tags. E2 changes only who may
  call and how they wait.

Risk retired: the DEV-24 class. A disk read can no longer be refused because of who is asking, and
#3209's watchdog sensitivity to that refusal goes with it.

## 7. BreenFS: no device wait under the mount lock (I7; coordinated with E5)

### 7.1 Why the format allows it

BreenFS is copy-on-write:

- a node written at generation G never changes in place (Rodeh 2008, which `docs/fs/breenfs-design.md`
  already cites); <!-- claim-lint:ok: format property stated in docs/fs/breenfs-format.md. -->
- its blocks return to free space no earlier than G+2 (the PENDING quarantine,
  `docs/fs/breenfs-format.md`);
- since #3245, the decoded-node cache is keyed by (address, generation).

The quarantine alone does not make a lock-free read safe. The format's reuse rule
(`docs/fs/breenfs-format.md` §2.5, lines 139-142) protects the last two durable commits, and
`promote_pending` applies it by generation arithmetic alone (`kernel/src/fs/breenfs/space.rs:235-258`). A
reader that drops the lock while reading generation P, and is still reading when commits P+1, P+2 and
P+3 have published, can be reading a block that P+3 converted to FREE and reallocated. Neither a pinned
root in memory nor a later CRC check prevents that: the CRC is checked after the device has already
returned the new owner's bytes. So E2.5 makes the pin govern reuse:

- **A pin table per device.** `DeviceMounts` (`vfs.rs:208-218`), which every mount of the device shares,
  read-only mounts included, gets a table of pinned generations and their counts. A reader registers its
  pin under its mount's state lock, at the mount's current durable generation, before it releases the lock. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Promotion honours the oldest pin.** A block released by commit R is reachable from generation R-1
  and older. So a PENDING extent with `released_generation` R becomes FREE only when both R ≤ T−2 (the
  format's rule) and R ≤ the device's oldest pinned generation. `promote_pending` takes that bound as an
  argument, and so does any other path that converts PENDING space. The format does not change. Pins
  delay reuse, and they do not reorder it.
- **The race with a commit in preparation.** Preparation runs without the mount lock (`vfs.rs:2780-2785`)
  and may allocate while a reader is registering. That is safe: a reader pins the durable generation D,
  and the generation in preparation is D+1, which frees only R ≤ D−1, blocks D does not reach. Every
  later preparation starts after D+1 publishes, and it reads the pin table when it computes its bound.
  The publication hold in §7.2 step 4 is therefore a progress rule, not a safety rule. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

So a node or data extent read without the mount lock stays valid for as long as the reader's generation
is pinned. Only the open generation's in-memory state (dirty pages, the replay log and the inode edits)
needs the lock. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 7.2 Read and lookup operations

A foreground operation runs in passes (an optimistic read with validation: Kung and Robinson 1981):

1. Under the lock, the operation runs in *no-wait* mode. Each cache access that would need the device
   records the request (block address, generation, kind) and makes the pass return `NeedsIo` instead of
   waiting. A pass that needs nothing completes as today. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
2. The operation pins the current committed generation and releases the lock. It submits the recorded
   reads into the buffer cache, verifies them by CRC, address and generation as today, pins the cache
   entries for itself, and parks on their completion.
3. It takes the lock again and repeats the pass from the current root. A pass that sees the same
   generation now hits the pinned entries. A pass that sees a newer generation may need new nodes and
   repeats steps 2 and 3.
4. Progress: after a bounded number of passes, the operation takes a publication hold. The commit worker
   waits for the holder's next pass before it publishes, so a stream of commits cannot starve a reader.
   The limit is a constant in the PR, chosen by the host test's interleavings.
5. Output: a pass exposes nothing to its caller until it completes. Today `read_directory` calls its
   sink for each entry as the walk reaches it (`vfs.rs:4645-4662`), and `getdents64` appends each record
   to its reply and advances its cookie in that callback (`kernel/src/syscall/fs.rs:1171-1199`). A pass
   that emitted entries and then hit a cold node would, on restart from the root, emit them again,
   possibly from a different generation. So a pass collects its results (directory entries with their
   cookies, a stat result, a lookup's inode) in a per-pass buffer. A pass that ends in `NeedsIo` throws
   its buffer away. Only the pass that completes hands its buffer to the caller's sink, in order, so one
   reply comes from one generation and has no duplicates. The buffer is bounded by the caller's request:
   for `getdents64`, the record bytes that fit the user buffer. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 7.3 Write paths and the commit worker

- **Writes** stage dirty data in memory under the lock, as today.
- **A full dirty budget.** Today the writer commits inline (audit R11). Instead, a foreground writer
  releases the lock, signals the commit worker and parks on commit progress, then retries. It never waits
  on a FLUSH while holding the lock. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **The commit worker never waits for itself.** `admit` also runs on the commit worker: `commit_due`
  stages mapped dirty pages, and their writeback goes through `admit` (`vfs.rs:2508-2569`, `:4320-4347`).
  Today's inline commit in `admit` exists so that the worker does not sleep for progress only it can make
  (`vfs.rs:2188-2196`). A worker that parked on commit progress there would stop commits, and fsync would
  wait for good. So admission on a full budget branches on who is asking: <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - a foreground writer parks, as above;
  - the commit worker does not park. If no other publisher owns the detached generation, it publishes
    the generation it already holds, as today, with the mount state lock released across the writes and
    FLUSH. If another publisher does own it, the worker stops staging mappings for this pass, records
    the remaining mappings as still dirty and returns to its loop, where that publisher's completion wakes
    it.
  Admission learns who is asking from the worker's own thread identity, recorded when the worker starts,
  and not from a flag a caller passes. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **The commit worker** freezes the generation under the lock and writes and flushes without it. It takes
  the lock again only to publish. E2.5 takes an inventory of every device wait currently reached under the
  lock and lists what each becomes in that PR's body, checked by the guard in §9. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
- **Contenders.** They always park, because every caller is sleepable (§3). The spin at
  `mount_lock.rs:136-138` goes, and so does the `EAGAIN` path. `preempt.rs`'s cooperative points stay
  until E2.10b makes the BreenFS syscalls preemptible, and then go. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 7.3a Device waits that are not read passes

The passes in §7.2 cover lookups and reads. Several other paths wait on the device under a
`MountLock` today. Two of those locks are device-wide gates in `DeviceMounts` (`vfs.rs:208-218`), so the
unpublished-mount exception in I7 cannot cover them: a published mount takes them too. E2.5 moves each
path as follows.

| Path today | Device wait under | Under E2.5 |
|---|---|---|
| A cold partial-page write or truncate: `edit_pages` reads the old page through `files.read_verified` (`vfs.rs:3303-3339`) | the mount state lock | Two phases. Under the lock, a no-wait pass finds the partly covered pages that are cold and returns `NeedsIo` with their (inode, index, generation). The writer pins, releases, reads those pages into a staging buffer and verifies them, then retakes the lock. If the file's extent identity and generation are unchanged it applies the edit from the staged pages, and otherwise it repeats the pass |
| Scrub (`scrub_pass`, `vfs.rs:3160-3177`) | the mount state lock | Under the lock it copies `space_root` and the generation and pins it. It walks that generation's nodes with no lock held, then retakes the lock only to record its progress |
| The durable-root check (`check_durable_roots`, `vfs.rs:2019-2032`) and snapshot status | the mount state lock | The same: pin the durable generation under the lock, release, read, and validate against the pin |
| The commit worker's writes and FLUSH (`vfs.rs:2886-2917`) | `DeviceMounts::publication`, a `MountLock` | `publication` stops being a `MountLock`. It becomes a `PublishToken` that serialises the publishers of one device's mounts, and only commit workers take it. Foreground operations no longer take it |
| A read-only snapshot read, which holds `publication` through its read so that reused SPACE nodes cannot change under it | `publication` | It pins its generation in the device's pin table (§7.1) instead. Pinned blocks are not reused, so it no longer needs to exclude publication |
| Snapshot deletion, which holds `selection` across its sync (`vfs.rs:3384-3398`) | `DeviceMounts::selection`, a `MountLock` | Under the state lock, deletion marks the root `Deleting`. A constructor that would select a `Deleting` root fails with `EBUSY`, as it would during today's hold. Deletion releases the lock, syncs, then clears the marker under the lock. `selection` becomes that marker and is held across no I/O |

I7's exception list then names exactly two things: a mount not yet published, and the `PublishToken`,
which is not a `MountLock` and which the I7 guard checks no foreground thread ever takes. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

### 7.4 The boundary with E5

E2.5 is the first step of E5 ("release the mount lock before I/O") and carries the I7 guard. E5 then adds
per-inode locks, per-node tree locks, N+1 copy-on-write over N with no replay, and the dentry cache, and
keeps I7 throughout. Under ruling DEV-53(2), E2.5 leaves the tree edits on a named I7 exception list
(below, under E2.5). E5's per-node locks and no-replay copy-on-write close that list, and E5's design
says so: its PRs remove names from the list in `tools/breenfs-host-tests/src/lock_order.rs` until it is
empty. The PR belongs to E2's sequence. If E5's lane starts first, the coordinator decides
which lane carries it (§12, Q3). It must not land twice.

ext2's lock (#728) moves onto the park contract in E2.2. It keeps holding its lock across device reads,
because the ruling names only BreenFS. Since #3250 the QEMU rig's disk rows run on a BreenFS root
(`userland/bbench/RIG.md:139-146`), so ext2's lock no longer bears on them (§10).

## 8. PR sequence

Each E2 PR follows the same rules:

- its check is its own first commit and is red on the code before it;
- a model reaches production code. A standalone model of the intended design can show that the design
  is consistent, but it cannot be red on the old tree, because it does not run the old code. So each check
  that claims a red result drives the production function through a seam: the decision under test is
  factored out of its caller into a function the production path calls, the check commit introduces
  that seam with no behaviour change, and the check then fails against today's logic with an observed
  wrong result. Where the effect lives in an exception return or a real switch, the check is a kernel
  test in the testing feature driven by a fixed point instead. A model may still enumerate
  interleavings on top of the seam. A check that cannot be red on the old tree, because it guards a
  mechanism the PR adds, says so;
- it runs its tests once, at its final head;
- it gets the other model family's review, including a clean-room provenance check (DEV-34(5));
- it adds no warnings on x86-64 or ARM64.

There are no effort-suite runs until the program's final run (DEV-30). The coordinator records a QEMU bbench
series before and after each PR that §10 says could move a row (DEV-31(3)).

| PR | Work | Needs | Tier-1/2 files |
|---|---|---|---|
| E2.1 | Clean-room event queue from B1 | — | — |
| E2.2 | Park contract: `park::context`, baselines, `park::wait`, receipts; the eight predicates in §1.2 converted | E2.1 | — |
| E2.3 | Parking and parked: preemption does not commit a sleep; non-preemptible halts become violations | E2.2 | `interrupts/context_switch.rs` (Tier 2) |
| E2.4x | x86 boot storage off the idle continuation: a CPU-0 kernel thread does the mounts and the program loads (DEV-48) | E2.2 | — |
| E2.4 | Block I/O caller rule: CannotPark removed, early-boot token, ARM64 init load in a kthread, completion modes collapsed | E2.4x | — |
| E2.5 | BreenFS: no device wait under `MountLock` (shared with E5) | E2.2 | — |
| E2.6 | `sync::` lock types and the validator (6a); raw spin locks migrated by subsystem (6b onward) | E2.2 | `per_cpu.rs` (Tier 2) only if the guard needs it |
| E2.7 | x86 syscalls with interrupts enabled, under the brake | E2.6 (x86 ISR inventory) | `syscall/handler.rs` (Tier 1) |
| E2.8 | `AddressSpace` object, mapping lock and page-table lock; faults and the mmap family off PROCESS_MANAGER; signal frames out of PROCESS_MANAGER | E2.2, E2.6 | `interrupts.rs` (Tier 2) |
| E2.9 | Restartable sleeping faults | E2.8 | `interrupts.rs` (Tier 2) |
| E2.10a-f | Preemptible syscalls by class (§4.4), with the `CpuPin` audit and the custody park | E2.6; x86 also E2.7; 10d needs E2.9 | `syscall/handler.rs` (Tier 1), once in 10a: the class table and the return-path TSS write |
| E2.11 | Retire the brake, the `Braked` class and the baselines | E2.10a-f; an empty `Braked` set | `syscall/handler.rs` (Tier 1) |

E2.3, E2.4 and E2.5 are independent of each other after E2.2, and E2.6 can run beside them. One lane
should own each, not several agents on one PR (DEV-30(3)).

### E2.1: clean-room event queue (B1)

- **Scope.** Replace `WaitQueueHead` and its free functions, and the two scheduler hooks B1 names, with a
  new implementation written from B1 alone. Update callers in the same change. Semantics are unchanged: B1
  requirements 1-11, including today's preemption contract (requirement 9) and the x86 halting waiter
  (requirement 11). The one addition is the owed-wake counter for a failed IRQ try-lock (§3.3). Later
  PRs change the rest.
- **Who writes it.** A lane that reads B1, the specifications B1 names, the public signatures and the
  callers. It does not read the old bodies or the documents §0 excludes.
- **Tests, check-first.** These are B1's list. The model drives a production queue, not a copy of the
  design. Its first commit puts the caller-facing operations from B1's table behind one trait that both
  today's `WaitQueueHead` and the new queue implement, with the scheduler hooks replaced by a recording
  test scheduler under `cfg(test)`. The same cases then run against both. For the semantics E2.1
  preserves, they are characterization checks: green on today's queue, which shows that the harness
  reaches production code, and green on the new one. The owed-wake case is the red one:
  - a host model that enumerates the interleavings of the waiter's register, check, sleep and finish
    steps against the waker's set-condition and wake steps, asserting requirement 1;
  - the same enumeration for timeout against wake, signal against wake, wake-one with two waiters, and a
    waker in interrupt context;
  - out of memory at reservation;
  - the IRQ try-lock under a held lock: the queue's links are unchanged, and the waiter is woken when
    the holder unlocks. The second half is red on today's queue, whose try-lock returns 0 and leaves
    no record of the wake;
  - a deferred wake from a context that holds a lock the scheduler path also takes: it completes
    without entering the scheduler lock, and the waiter is woken by its CPU's inbox drain;
  - requirement 6 after each way a wait can end;
  - the existing queue unit tests, reworded to the new names;
  - the structure tests B1 lists, unchanged.
- **Risk retired.** Assessment A1's provenance. The primitive's invariants become written down and checked
  against a model.
- **Rows.** No row is predicted to move. A before-and-after series shows it is neutral on
  `process.fork-exec`, `ssh.round-trip`, `network.tcp-*` and `disk.*`.
- **Boot.** One ARM64 QEMU boot with the standard boot test. The host model is sequentially consistent, and
  where the barriers sit on a weakly ordered CPU is a publication-order effect it cannot settle.

### E2.2: the park contract

- **Scope.** §3.1-§3.4: `park::context`, `park_baseline` set at syscall entry and in kthreads,
  `park::wait` and `park::wait_any` on the E2.1 queue, `park::announce` and `park::should_wake`, and the
  violation receipts. The eight predicates in §1.2 are converted to `park::context()`.
- **Behaviour change.** Only one: a kthread holding a raw spin lock (depth 1, baseline 0), which today parks
  while holding the lock, now gets a receipt and an error. Publication keeps today's protocol: a
  baseline-0 waiter's `Parking` state is published at depth 1, raised inside `park::wait`, until E2.3
  (§3.2).
- **Tests:**
  - a host table test of `context()` across its input space;
  - a host model of the baseline: each `WaitEnd` returns with the caller's entry depth (B1 requirement 9);
  - a host model of the commit transaction, for `wait` and for `wait_any` over two queues. It places a
    wake, a signal of each mode, a kill and a passed deadline at each point from step 2 to after the
    switch, including between step 2 and step 3. It asserts that each wait ends once with the first
    arrival's reason, that no node tagged with its `seq` stays linked, that a stale-`seq` wake or
    deadline does nothing, and that entry depth and mask are restored on every end; <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - a host model of publication: from the moment a baseline-0 waiter publishes `Parking` until its
    switch, no interrupt exit in the model reads depth 0;
  - a structure test that no file outside `kernel/src/task/park*` compares `preempt_count()` with 1 or 0
    to decide whether to sleep, or adds a level for a wait. On today's tree it finds the sites in §1.2.
- **Risk retired.** "Whether code may sleep is an unstated property of its caller" (R4). The
  level-arithmetic hazard (the #672 underflow guard's class).
- **Rows.** No row is predicted to move. **Boot.** Not needed: the predicate is pure, and the host tests settle it.

#### E2.2 as built: deviations (ruling DEV-39(2))

The builder resolved these details against the code. Each has one sentence of reason.

- **Where the wait word lives.** Each `Thread` holds its wait word (`park::ParkState`), because ARM64 threads
  have no wake record until the wake index is published and so cannot hold it there.
- **How wakes carry the sequence.** A queue waker ends the word's current wait while it holds the queue
  lock with the waiter linked, and the timer heap ends a live I/O deadline as `Timeout`. The R17 inbox
  carries no sequence, so a late inbox wake makes the thread runnable with its word unchanged, and
  `park::wait` publishes again. This keeps the inbox's interface as it is. Signals and kills are seen at
  the waiter's own checks, which §3.3 already allows.
- **Where the baseline is set.** `KillCustody::enter_syscall` sets it and `resume_user_time` clears it.
  Both syscall entries call the first, and both returns to user mode call the second, so the Tier-1
  `syscall/handler.rs` is not edited.
- **"Dispatching".** Until E2.4's early-boot token, this is a current thread and, on ARM64, the timer
  running, the conditions the converted predicates tested.
- **More `park::Braked` sites.** The BreenFS commit and scrub workers, ext2 writeback and the input
  release service hold a level across their waits the way a syscall does, as the test-loader does. They
  take the guard in E2.2, and so does the test-loader (the design had it in E2.4). Otherwise the converted
  predicates would refuse them. The test-loader's boot-tests step that lets its CPU dispatch uses
  `park::without_braked`.
- **The census is wider than §1.2's table.** `tests/park_contract_structure.rs` also found the serial
  console writer's predicate, the commit signal and block cache waits' added level, and the input
  service's level. E2.2 converts those. It classifies the other drivers' predicates (virtio-blk,
  virtio-sound, NVMe, GPU) as E2.4's (§6). It classifies the syscall waits that release the brake by hand
  (futex, signals, sleep, wait4, poll and select, sockets, pipes and FIFOs) as E2.10's, by class, and the
  custody loop as E2.10a's.
- **Sleeps not yet on `park::wait`.** `schedule_current_wait`, `Completion`, the syscall prepared waits
  and the retry pause release one level, if one is held, through `park::release_for_sleep`, as they did
  before. Where they chose a sleep path by depth, they now ask `park::sleepable_braked()`: sleepable at a
  baseline of exactly 1, because that path releases exactly one level. So `Completion` still polls for a
  depth-0 kernel thread until E2.4 collapses its modes.
- **The boot continuation.** On ARM64 it runs as CPU 0's idle thread and reaches the BreenFS mount lock,
  the commit signal and the block cache when it resolves init's path. Those waits keep their pre-E2.2
  sleep for it, with a receipt, through `park::wait_allowing_boot_idle`, until E2.4 moves its storage
  reads into `init-loader`.
- **Refusals in callers with no error channel.** MountLock spins as before, the block cache wait returns
  to its caller's recheck, the commit signal returns EINTR, and AHCI keeps `CannotPark` on x86 and its
  polling on ARM64 (E2.4 removes both). The "nested preemption guards" assertions in the block cache and
  commit signal waits are replaced by the refusal.
- **Smaller details.** A depth below the baseline is `LocksHeld(0)`, because the design names no variant
  for it. `wait_any` takes at most 8 queues (`WAIT_ANY_MAX`), so the wait path does not allocate. AHCI's
  recovery deferral, written for a masked caller, admits `IrqsMasked` as well as `Sleepable`. On ARM64 a
  `park::wait` keeps the wait-site PC its publication recorded, because the generic path cannot pass its
  caller's return address.

### E2.3: parking and parked

- **Scope.** §3.5: the `Parking` state, requeueing on an involuntary switch, and committing only in
  `park::wait`. The non-preemptible branches of `arch_halt_while_blocked` become violations. The
  "yield before parking" workarounds go, because a committed park switches away. The level that
  `park::wait` raises around publication in E2.2 (§3.2) goes in this PR, in the same commit as the
  requeue, so no tree has one without the other.
- **Tests:**
  - a host scheduler-state check through a seam: the first commit factors the interrupt-exit decision
    on ARM64 (`arch_impl/aarch64/context_switch.rs:5405-5420`) and x86 (`can_schedule`,
    `interrupts/context_switch.rs:243-281`) into one function of (thread state, depth, voluntary or not)
    that both exits call, with no behaviour change. The check calls it. Publish, then an involuntary
    switch at depth 0, leaves the thread runnable: red on today's ARM64 decision, which switches the
    published thread out as blocked. Publish, wake, commit ends `Woken` with no sleep. Publish, commit,
    wake ends `Woken` once;
  - a kernel test in the testing feature, driven by a fixed point: a kthread at baseline 0 publishes
    `Parking` at depth 0, through a test-only entry that skips E2.2's publication level, the test forces an interrupt exit with `need_resched` set at a named point before the
    commit, and checks that the thread runs again without a wake. This is the real exception return,
    which the seam cannot reach;
  - a structure test that no task-context wait halts as current outside idle, the early-boot path and the
    pinned-idle case.
- **Risk retired.** The stranded lock holder of #1163 and #1155. x86 `can_schedule`'s BlockedOnIO gap
  (#666, #508).
- **Rows.** `process.fork-exec` is the candidate, because the parent's wait4 sleeps and wakes. It is 11.58x
  Linux today, and most of that is fork and exec work, so the prediction is a small move. The series
  decides.
- **Boot.** One ARM64 QEMU boot: the interrupt-exit switch path is the hardware exception return.

#### E2.3 as built: deviations (ruling DEV-39(2))

The builder resolved these details against the code. Each has one sentence of reason.

- **The seam's inputs.** `park_core::exit_switch` decides from the thread's state, its wait word's phase and
  whether a reschedule is pending. Each exit calls it once its own depth gate has admitted a switch, and
  those gates stay where they are, because ARM64's runs before the deferred-requeue drain and the scheduler
  lock and x86's before its PREEMPT_ACTIVE check.
- **"Voluntary" is the word's phase.** A thread on `park::wait` switches by its own choice only once it has
  committed (`Parked`), so the phase carries what a voluntary flag would. A word that is `Idle` belongs to
  a wait not on `park::wait` and keeps the rule from before E2.3, and so does an ended word, whose
  scheduler wake follows its arrival.
- **How the requeue works.** The exit's new `ExitSwitch::Requeue` returns the thread to running, as ending
  a wait does (no live deadline, `blocked_in_syscall` clear), under the lock that owns it
  (`park::apply_exit_switch`). It keeps the queue entry and the word, so a wake still ends the wait.
  E2.2's commit is a compare-and-swap on the word, not the scheduler transaction §3.3 describes, so
  the commit cannot see the requeue. Instead the commit's switch finds the thread running and returns at
  once, and the wait publishes again and redoes its signal and deadline checks. A preempted wait pays one
  extra pass.
- **x86's `can_schedule` is unchanged.** It admits a thread published blocked on I/O only when a
  reschedule is pending, which is the runnable rule for an uncommitted wait. The gap its comment records
  (#666, #508) is closed by the mandatory check's decision and by the halt rule below. Admitting
  `BlockedOnIO` there would also have changed the switch of the x86 waits not on `park::wait`, which no
  ARM64 boot can show.
- **Violations without an error channel.** `arch_halt_while_blocked` returns `()`, and its callers loop
  on their own state. A caller that may not switch away gets a receipt (`park::halt_as_current`), naming
  the levels it holds, and keeps its halt. This is the same treatment E2.2 gave its refusals in such
  callers. E2.4 and E2.10 move those waits onto `park::wait`, where the refusal is an error.
- **Which "yield before parking" steps went.** The park's own x86 switch (`halt_blocked_current`) no
  longer sets a reschedule first. The 17 `yield_current(); arch_halt_while_blocked()` pairs in syscall and
  driver waits not on `park::wait` stay. Those waits have no committed park yet, and their classes move
  in E2.4 and E2.10.
- **The HALT census kept a shrinking list.** It found 8 kernel threads that publish a timer or plain
  block and halt as the current thread themselves. E2.3 first converted the 8 to sleep through
  `arch_halt_while_blocked`. That tree's ARM64 QEMU boot soft-locked at about 5 s, in `test_deferral`,
  before any boot test, and a baseline boot of main with the same script and image did not. The
  conversion was the suspect and was taken back out, but the next boot soft-locked the same way: the
  cause was the pty hangup daemon's bare brake (next item), not the conversion. The conversion stays
  out of E2.3 because no tree with both the conversion and that fix has been booted. The 8 moved
  together with #4659, where one of them, kloopbackd, held up the readers it woke for up to a tick. The
  census in `tests/park_contract_structure.rs` allows no such site now.
- **A syscall's back-off releases its brake.** mlock's population retry, when another thread is
  installing the page, set a reschedule and halted as the current thread at the syscall's braked level,
  so the interrupt that ended the halt could not switch it away, and no receipt recorded it. It publishes
  no blocked state, so the HALT census did not see it. It now backs off through `park::retry_pause`, which
  releases that level for the halt. `retry_pause` records a receipt at its caller's site when the caller
  holds more than that one level. A structure check finds a direct halt anywhere under
  `kernel/src/syscall`.
- **Three more `park::Braked` sites.** The pty hangup daemon, the x86 console input clock and xHCI's
  `wait_console_ready` took a bare `preempt_disable()` so that `Completion` would sleep as in a syscall.
  Since E2.2 that is `LocksHeld(1)`, and the wait spins its CPU for its timeout. On this PR's first two
  ARM64 boots the hangup daemon held CPU 2 that way and the soft-lockup watchdog fired. They hold the
  guard now, as E2.2's list of `Braked` sites does, and a BRAKE census in
  `tests/park_contract_structure.rs` finds the shape.
- **The kernel test's feature.** It is a `boot_tests` case, because the test registry is built under that
  feature.
- **E2.2's publication check.** Its host check that a baseline-0 publication reads depth 1 or more is
  replaced by the I4 check, because this PR removes that level.

### E2.4x: x86 boot storage off the idle continuation (ruling DEV-48)

A DEV-48 addition, on the model of E1-2x (DEV-42). E2.4's design-fit stop (ledger, 12:34 AM ET on
2026-11-28) found that x86's boot continuation, idle/0 and so CPU 0's idle thread, read storage after
`start_application_processors` had the APs dispatching (`kernel/src/main.rs:610` onward on 5aa428fc). Under
E2.4 as designed those reads would get `NotSleepable`, and the R240 would not mount its root. E2.4x
goes first, and E2.4 then follows as designed.

- **Scope.** A sleepable kernel thread pinned to CPU 0 does the x86 boot's storage work: the install
  copy, the root and home mounts, `bind_home_if_unmounted`, `fence_seal`, the init load and the testing
  profile's test-binary loads.
- **Test.** `tests/x86_boot_storage_structure.rs`, its own first commit. It reads `kernel/src/main.rs`
  with comments and strings blanked, takes the body of `kernel_main_on_kernel_stack_checked` after its
  `start_application_processors()` call plus the `main.rs` functions that text calls, transitively, and
  refuses the storage entry points the continuation called before E2.4x. Red on 5aa428fc: 11 findings,
  through `kernel_main_continue` and the three single-program test modes. A second case requires those
  reads to be reached from the kernel thread's entry, so the check cannot pass on a tree that stopped
  mounting. The scan sees named calls in `main.rs`; a read inside a library function the continuation
  calls is outside it, and the list names the reads `main.rs` made itself.
- **Risk retired.** The DEV-24 shape at boot on x86: `mount_home` after `mount_root`, an idle reader
  against a `breenfs-commit` worker that owns AHCI port 0.
- **Rows.** The rig is ARM64 QEMU, and this PR changes x86 boot code alone (1 kernel file, `kernel/src/main.rs`), so it moves 0 rig rows.
- **Boot.** x86 has no QEMU (S23). The x86 boot evidence is the coordinator's next R240 flash through
  the one-reboot try-once path (DEV-32/33), whose rollback is the safety net. No ARM64 boot: the PR
  changes no ARM64 code.

#### E2.4x as built: deviations (ruling DEV-39(2))

- **One thread, two phases.** The thread, `boot_storage`, starts where the mounts ran. Its first phase is
  the mounts, and the boot continuation halts until it ends, so the `boot_tests` gates, the kthread tests
  and the oracles after it still see a mounted root, and BTRT's mount milestone still precedes its
  finalize. It then parks until the continuation releases it from the place `production_init` was
  spawned, under the same brakes, and runs the program phase after the last brake release, as
  `production_init` did. The split is forced by x86's idle rule: once a thread reaches Ring 3, a
  dispatch of the idle thread restarts at `idle_loop` and drops boot's saved context
  (`interrupts/context_switch.rs`), so the continuation may wait for the thread only before a user
  process exists. <!-- claim-lint:ok: describes the code in kernel/src/main.rs and kernel/src/interrupts/context_switch.rs at this PR's head. -->
- **The name.** The kernel thread is `boot_storage`, not `production_init`, because it runs in each
  profile and in testing loads no init. Production's PID 1 path, `run_x86_production_init`, is unchanged
  and is its program phase.
- **Testing moves registration with the loads.** The thread loads the test programs, creates their
  processes and then runs the contract tests, holding a `park::Braked` level as ARM64's `test-loader`
  does. Loading alone cannot be split from creation: about 85 test programs of about 250 KB each would
  have to sit in the fixed 64 MiB kernel heap at once (audit T3), and the continuation cannot wait for
  the thread once test processes run. The contracts move because they need registration's process
  tables. In the serial, the RING3_SMOKE and registration lines now follow the continuation's
  POST_COMPLETE checkpoint and PRECONDITION lines, and CHECKPOINT B reports no user threads in testing.
- **The other profiles.** The interactive profile's `init_shell` load and the three single-program modes
  (`dns_test_only`, `blocking_recv_test`, `nonblock_eagain_test`) move too, because they are
  `kernel_main` reads after AP start and the check covers them. Their idle loops stay on the
  continuation.
- **The fault legs.** `fs_fault_inject` stays between the root and home mounts. `ext2_lock_race` moves
  from after the `boot_tests` gates to the end of the mount phase, after `fence_seal`, because it reads
  the mounted root and needs only a running scheduler, which the thread has (the review answers below
  place it just outside the braked mount phase). `block_fence_inject` stays after `fence_seal`.
- **The continuation's wait.** It halts with interrupts enabled at depth 0 until the thread reports its
  mounts: a flag wait, with no storage access. A fatal root-mount failure halts the thread after
  `BREENIX_ROOT_MOUNT_FATAL`, and the continuation keeps waiting, so the boot stops at the same line as
  before.

#### E2.4x review answers: more deviations (PR #3283 review, ruling DEV-39(2))

- **"Sleepable" is one braked level on today's tree.** DEV-48 asks for a sleepable kernel thread. Both
  phases run under `braked(..)`, one `park::Braked` level, as `breenfs-commit` and ARM64's `test-loader`
  do (§3.2), because at baseline 0 the thread could be preempted inside AHCI's `PORT_IO_LOCK` spin
  section with a braked `breenfs-commit` then spinning on CPU 0, and `completion::wait_sleeps` (idle, or
  exactly one braked level) would make its block waits poll against VirtIO's 30 s bootstrap cutoff. The
  park between the phases is at baseline 0, and E2.4's completion collapse does not change this choice.
- **`ext2_lock_race` runs after the braked mount phase**, still before the thread reports its mounts,
  because its driver only starts and waits for kernel threads that take their own braked level and needs
  its CPU preemptible.
- **The storage self-tests move to the thread.** AHCI attach (with IDENTIFY) and the VirtIO and NVMe
  sector-0 reads leave the continuation's `run_post_init_self_tests` for `run_storage_self_tests`, the
  thread's first step, because each waits for a block completion after AP start (§6 boot order). They
  now follow `bcm5720::start_networking`, `xhci::init` and `gk208::initialize_clocks` rather than
  precede them; disk order is unchanged, because `block::devices()` lists controllers in a fixed order.
- **Serial storage commands get their own thread.** TEST, FORKTEST and EXECTEST load programs from
  disk, and the non-production console executor runs on the idle continuation, so each command runs on a
  braked kernel thread of its own (`serial_storage_command`). The executor itself stays where it was.
- **The end of loading follows the last test process.** x86 testing opens BTRT's loading bracket before
  its first test process and closes it, and starts the completion reporter, after the late `hello_time`,
  as ARM64's `test-loader` brackets its loads. Before this, the reporter started before that
  `hello_time` and x86 had no BTRT bracket, so early exits could finish either report early.

### E2.4: block I/O caller rule

- **Scope.** §6.
- **Tests:**
  - the DEV-24 regression, through a seam. An ordinary sleepable caller at depth 0 or 1 already parks
    today (`can_park_for_port_io`, `ahci/mod.rs:427-436`), so a model of "a sleepable caller arrives
    while the commit worker owns the port" would be green on the old code and could not show the fix. The
    failing case was a specific context: PID 1's image load issued from the boot continuation at depth 2
    while `breenfs-commit` owned port 0 (`tid=Some(1) preempt_count=2 port_owner=21` in DEV-24's
    serial). The check's first commit factors admission's decision out of `begin_port_io` into a
    function of (current thread, idle or not, depth, interrupt context, timer running, port owner) that
    `begin_port_io` calls, with no behaviour change. The check then has three parts:
    - it feeds that function the recorded DEV-24 context and an owned port, and gets the old answer,
      `CannotPark` on x86 and the `yield` poll on ARM64. That shows the seam reaches the old path;
    - it runs the boot handoff the same way: each init-image load that E2.4 moves (§6 boot order) is
      issued from its new context, the `init-loader` kthread at baseline 0 and depth 0, against the same
      owned port. It must park and get the port after `end_port_io`. On the pre-change tree the ARM64
      post-SMP fallback reads still come from the boot continuation, CPU 0's idle context, where the
      predicate answers no and ARM64 polls instead of parking. So this part is red there;
    - the same function, given the DEV-24 context under the new rule, returns `NotSleepable` with a
      receipt, not a poll or a silent retry;
  - an atomic caller gets `NotSleepable`, a receipt and no data;
  - the early-boot token is refused after revocation, and polled I/O with the token while the port has an
    owner is refused;
  - the updated expectations in `tools/breenfs-host-tests` and `tools/vfs-host-tests`;
  - a structure test that `CannotPark`, the admission `yield` loop and the level arithmetic are gone;
  - a `park::context` table case for the testing loader: one level held at baseline 0 is
    `LocksHeld(1)`, and the same level held as `park::Braked` is `Sleepable`;
  - a structure test that `kernel_main` on ARM64 reaches no storage read and no `spawn_as_current`
    after the first dispatch, and that `run_test_loader` takes `park::Braked` and no bare
    `preempt_disable`;
  - the revocation assertion: a host test that revoking the token while an attached device's
    completion source is unarmed yields that device's receipt and an error for its requests, not a poll.
- **Risk retired.** DEV-24 and its family (#3209). Context-dependent I/O modes.
- **Rows.** The rig's disk is virtio-blk, so its rows cannot show the AHCI change. They can move
  through E2.4's virtio-blk change, where the completion mode collapses to a park. The before-and-after
  series reads the rig's disk rows (sequential, small-files, walk and fsync, on the BreenFS root since
  #3250) for that, and attributes any move to virtio-blk waits, not to AHCI. On the R240 the effect is
  boot and dev-loop reliability, read from the next kernel-only flash.
- **Boot.** Boot order is a hardware-timing effect the host tests cannot settle, and E2.4 changes it on
  two ARM64 paths. So it gets two ARM64 QEMU boots with the repo's standard scripts, one per path:
  - the testing boot (`test-loader` under `park::Braked`), which must load its whole roster;
  - the production-profile boot (`docker/qemu/run-aarch64-prod-profile-boot-test.sh`), where
    `init-loader` starts PID 1.

  x86's part reaches hardware at the coordinator's flash.

#### E2.4 as built: deviations (ruling DEV-39(2), DEV-48(3))

The builder resolved these details against the code. Each has one sentence of reason.

- **The token lives in the park module.** `kernel_main` mints it (`park::mint_early_boot_io`) and
  revokes it (`park::revoke_early_boot_io`), and `park::io_context()` answers `IoContext::EarlyBoot`
  only while it is held, because passing a value from `kernel_main` through the VFS, BreenFS and the
  block cache to `begin_port_io` would change those subsystems' interfaces, and before the first
  dispatch the boot thread is the only thread, so the held state names it.
- **Where the token is revoked.** ARM64 revokes right after `timer_interrupt::init()`, before the
  secondaries are released, and x86 right before `start_application_processors`, the first dispatch
  ruling DEV-48 names; from there the revocation is `park::context()`'s "dispatching" input, which
  replaces E2.2's stand-in (a current thread and, on ARM64, the timer running).
- **The refusal's error.** A refused request surfaces as the driver's typed read receipt
  (`AhciReadError::NotSleepable`, and the virtio gates' `gate-not-sleepable` stage), which BreenFS maps
  to EIO, rather than as a new `BlockError::NotSleepable`, because those receipts already carry the
  phase and context the read-failure path records. Both are pre-issue, so neither latches the volume
  read-only, and so is a virtio device's `irq-unavailable` refusal, which comes before the transfer. `WaitPublication` and the virtio kill stages keep EAGAIN, because they are kill refusals,
  which E2.10a's custody park owns. <!-- claim-lint:ok: describes kernel/src/fs/breenfs/vfs.rs read_cause_errno and latches_on_read at this PR's head. -->
- **Early boot and a busy device.** Early boot is the only thread, so an AHCI port, a request gate or
  a chain slot that is busy there is refused (`EarlyBootPortOwned`, "already in progress during early
  boot"), not waited for.
- **`Completion` keeps its own sleep.** It decides by the caller rule (sleep, the early-boot poll, or
  `NOT_SLEEPABLE`, which is EIO), and its sleep releases the whole baseline
  (`park::release_baseline`), so a sleepable caller at any baseline switches; but it keeps its
  waiter-tid wake (the R17 inbox and the x86 halted-CPU kick) rather than moving onto `park::wait`'s
  queue, because `complete()` runs in interrupt context in the block drivers and the queue's IRQ
  waker would change that wake path. Its idle branches (`wait_idle_completion` on both architectures)
  are gone: idle may not wait for a device.
- **The `init-loader` holds `park::Braked`.** The design names baseline 0. The thread holds one
  `Braked` level, as the `test-loader` and x86's `boot_storage` (E2.4x) do, because AHCI's port lock is
  a `spin::Mutex` that does not raise the preemption depth, and preempted inside it the loader would
  leave a braked contender spinning on its CPU. The context is still `Sleepable`, and the host check
  feeds the decision that context.
- **PID 1 starts through the scheduler.** `launch_init_from_elf` goes. `start_init_from_elf` creates,
  designates and publishes PID 1 and spawns its thread, and `test_disk::run_userspace_from_disk`
  spawns `init_shell` the same way, because a kernel thread cannot return into PID 1 as the boot
  continuation did. The idle-context resets and the TTBR0 switch that return needed go with it: the
  scheduler's switch installs init's address space under its ASID, as for the test processes. The
  `boot_tests` ProcessContext cohort runs there under `park::without_braked`, as the `test-loader`
  runs it.
- **The VMware poller (DEV-48(3)).** `ahci::start_completion_poller(cpu)` starts one CPU's poller.
  CPU 0's starts just before the revocation and arms the AHCI completion source. Each secondary's
  starts in `secondary_cpu_entry_rust` once the CPU is counted online and before it unmasks
  interrupts, because `spawn_on_cpu` refuses a CPU not yet counted online. The poller's thread ID is
  published at the spawn, so the CPU is ready before the poller first runs. A CPU without a poller
  refuses a sleeping request with `CompletionNotReady` rather than polling.
- **A secondary that arrives out of order (the #3298 review).** DEV-48(3) starts each CPU's poller
  before that CPU dispatches. A secondary that comes online ahead of a lower-numbered one is not yet
  counted online, so its poller starts at the arrival whose count covers it
  (`admission::pollers_to_start`), after it has begun dispatching its idle thread, because
  `spawn_on_cpu` refuses a CPU the count does not cover and the scheduler treats that CPU as offline
  until then.
- **The readiness table.** `park::attach_completion_source`, `arm_completion_source` and
  `completion_source_ready` sit over a fixed table (`park_core::CompletionSources`) with a slot for
  each source the drivers can attach (`BLOCK_COMPLETION_SOURCES`: AHCI's controller, virtio-blk-pci's
  device and each VirtIO MMIO block device, the bound `block_mmio.rs` asserts), and the
  revocation writes one `READINESS_RECEIPT` serial line per device that is not armed. The AHCI
  controller and the virtio-blk MMIO devices attach armed when their interrupt is routed and unmasked
  at attach. x86 virtio-blk PCI attaches unarmed and is armed where `run_post_init_self_tests` unmasks
  its legacy lines after AP start, because moving that unmask ahead would move IRQ 10 and 11 on the
  R240 too, where AHCI may complete on INTx; so an x86 QEMU boot's revocation names
  `virtio-blk-pci 0`. NVMe registers no source: its completion is INTx where that is routed, and
  otherwise the device's own poll of its completion queue, which a sleeping caller parks between, so
  I8 holds (the caller does not spin).
- **x86 AHCI arms its interrupt before IDENTIFY.** x86 attaches on the `boot_storage` thread after the
  first dispatch, so `AhciController::init` enables MSI (or INTx) before `init_common` issues IDENTIFY,
  and `init_common` keeps GHC.IE set when an interrupt is armed. A controller with neither now has no
  completion source, and its sleeping commands are refused rather than polled.
- **The GPU waits.** `wait_for_completion`, `wait_for_traced` and the GK208 copy-engine recovery
  pause keep the prepared wait, and a baseline-0 kernel thread takes a syscall's shape for it through
  `park::Braked` (`park::braked_for_prepared_wait`) rather than a bare level, because moving them onto
  `park::wait` would also need `gpu::notify()` to end its waiters' park words instead of unlinking
  them, a change to the GPU wake path (#2003's lock order) that belongs with E2.10's conversion of the
  prepared waits. `gpu::arch::poll_pause` releases the baseline through
  `park::with_baseline_released`.
- **The request gates.** The virtio-blk PCI and MMIO, NVMe and virtio-sound PCI and MMIO gates wait on
  `park::wait`, and the admitted `IoContext` rides on the request guard to pick the chain window, the
  completion wait and NVMe's polling, because the context is decided once, at admission. The x86
  virtio-sound silence test moves from the idle continuation to the `boot_storage` thread's
  `run_storage_self_tests`.
- **The seam's architecture input goes.** The seam commit's `Arch` and `Admission::Poll` existed to
  give the old answer, so the fix removes them with the check that read that answer; both
  architectures now decide by one rule.

### E2.5: BreenFS lock order

- **Scope.** §7.1-§7.3.
- **Tests,** in `tools/breenfs-host-tests`:
  - **the I7 guard:** the test block device fails when a device request is submitted or waited on while
    any `MountLock` is held, counted per thread from the existing `Event::Acquire` and `Event::Release`
    hooks (`mount_lock.rs:107`, `:119`). It is red on the old code at the first node-cache miss
    under the lock;
  - **a fixed interleaving:** reader A misses a node and blocks in the test device on a barrier. Reader B's
    stat of a cached inode completes before A's device is released. Red on the old code;
  - **commit races:**
    - a commit publishes G+1 while A waits on a node of G, and A's retry returns results consistent with
      G+1, not a mix of G and G+1;
    - a publication hold after the bounded number of passes lets A finish while commits keep arriving;
    - **reuse past the horizon:** A pins generation P and blocks in the test device on a read of a
      block that P+1 releases. With the publication hold disabled, commits P+1 to P+4 publish and
      allocate. The released block stays PENDING, and A's read returns P's bytes. Red on today's
      `promote_pending`, which frees it at P+3. The same case with A on a read-only mount of the
      writer's device;
  - **the write path:** a full dirty budget makes the writer park on commit progress without holding the
    lock;
  - **a late miss in readdir:** a `getdents64`-shaped sink reads a directory whose first leaf is
    cached and whose second is cold, so the pass emits at least one entry before it needs the device.
    A commit that adds an entry lands while the read is out. The reply has no duplicate names or
    cookies, and every entry in it comes from one generation. Today's tree never restarts a walk, so
    this check passes there: it guards the new mechanism, not an old defect. In E2.5 it goes in after
    the commit that adds passes and before the commit that adds the per-pass buffer, and it is red
    between the two; <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - **the worker path:** a full budget reached while the commit worker stages mapped dirty pages. In
    one case the worker owns the detached generation, and in the other another publisher does. In both,
    a concurrent fsync completes and the worker is never parked on commit progress. A variant of the
    check against §7.3's earlier rule, where every full-budget caller parks, deadlocks in the model,
    which shows the case is reached; <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - **the §7.3a paths, each with a cold cache under the I7 guard:** a partial-page write, a truncate to
    the middle of a page, a scrub pass, the durable-root check, snapshot status, a read-only snapshot
    read and a snapshot delete. Each is red on the old code at its first device read, or at its
    `publication` or `selection` hold. The guard also fails if a thread outside the commit worker takes
    the `PublishToken`. The partial-write case adds a commit between the staging read and the retake,
    and checks that the edit is redone against the new generation.
- **Risk retired.** The BreenFS half of DEV-24 (R10). One reader's device wait stalls the whole mount,
  including commit publication.
- **Rows.** On the QEMU rig, the disk rows, which run on a BreenFS root since #3250 (§10), and the
  Breenix compile rows, whose cargo jobs share one mount. On the R240, `disk.stat`, `disk.create` and
  `disk.unlink` while the commit worker is active, and `compile.cargo-noop`. DEV-23's ban still keeps
  `disk.walk` and `disk.sequential-*` off the R240 until #3226 closes.
- **Boot.** Not needed. The host harness runs the production BreenFS code and settles lock order and the
  interleavings.

#### E2.5 as built: deviations (rulings DEV-39(2), DEV-53)

Ruling DEV-53 chose option B: E2.5 keeps §7's scope, and the tree edits that read cold nodes under the
state lock become a named I7 exception list. The builder resolved these details against the code. Each
has one sentence of reason.

**I7's exception list.** Each name is an `i7::exception("...")` scope in `kernel/src/fs/breenfs/vfs.rs`.
The host guard (`tools/breenfs-host-tests/src/lock_order.rs`) fails on a device request made under a
`MountLock` outside these scopes, and `I7_EXCEPTIONS` pins the list: a scope the list does not name, or
a listed name with no scope left, fails `i7_exception_list_names_exactly_the_sites`. E5 empties it.

| Scope | Paths |
|---|---|
| `mutation` | namespace, attribute, data and snapshot changes: create, mkdir, symlink, link, unlink, rmdir, rename, setattr, xattr set and remove, write, truncate (not its tail lookup, a no-wait pass), mapped writeback (not its setup in `mapping_io`, which runs as passes), clearing a mapping's privilege bits, snapshot create, delete and rename, staging attach and detach, with their admission reads |
| `apply_touches` | a read's pending touch stamps, applied as an edit of their own after its pass |
| `refresh` | the refresh loops in `edited()` and `materialize()` |
| `replay` | N+1's changes replayed onto N's view in `materialize()` |

`i7::strict()` takes a data edit's page reads back out of the `mutation` scope, so 7.3a's first row stays
under the guard.

**The guard and the passes.**

- **The guard counts holds at the hook sites.** A thread-local count is kept where `MountLock` observes
  `Event::Acquire` and `Event::Release`, rather than through the observer, because the observer is one
  callback per thread and the guard has to see the requests of each thread a check starts.
- **No-wait mode is per thread.** A pass's owner is a thread token held in the mount's `DecodedNodes`,
  which the mount's stores share, because the commit worker reads the frozen generation through
  those stores with no lock while a foreground pass runs.
- **What the no-wait store checks.** The pending commit, the decoded cache, the operation's held nodes
  and `BufferCache::pin`, and not `read_verified`, whose admission ticket queues even a hit behind another
  thread's request (ruling DEV-53(3)).
- **Held nodes, not pinned cache entries.** Step 2's "pins the cache entries for itself" becomes a set of
  decoded nodes the operation owns and lends to each of its passes, because the node buffer cache is
  private to a view and the decoded cache is budgeted, so neither can promise the next pass a hit.
- **The read with the lock released.** BlockDevice is synchronous, so submitting and parking is one read
  (ruling DEV-53(3)). It goes through a `NodeFetcher` of the view that recorded the miss: the bytes enter
  that view's buffer-cache keyspace and the decoded cache, as the view's own read did, because with a
  temporary store a refused decoded insert left the node uncached and `metadata_cache_stat_10000` read 386
  nodes after a commit instead of 2. The fetcher reads the device outside the cache's admission queue,
  which is keyed by the view, because a caller reading through the view under the state lock would queue
  behind the fetch; the reader's pin keeps writes off those blocks. A view's cache identity is now a
  counter rather than its box address, so a reused address cannot inherit another view's entries.
- **Data runs go straight into the caller's buffer.** A clean run a pass could not take from memory is
  read with the lock released into the caller's buffer, and a later pass keeps those bytes when it
  reaches the same run (file range, device blocks and checksums), because with pinned cache entries a
  read larger than the cache could not complete. The mapping overlay stays in the pass under the lock,
  because `file_map::overlay` relies on the mount guard to pin its frames.
- **Raw node reads carry a generation ceiling.** A deferred `NodeStore::get` records its store's
  generation, because the fetch has to verify the node against the view that asked for it. `Held` keys
  the raw bytes it lends by address and that generation (review M3 on #3310), because one address can
  hold different nodes in two views a read-only mount moves between.
- **A read-only mount's passes follow the newest publication** (review M2 on #3310). Each pass starts
  with `observe_publication`, which only read() ran before, and a pass that needed the device pins with
  `DeviceMounts::pin_published`: under the `published` lock, and only while its view's generation is the
  newest published, else it passes again. The reason: the blocks a generation P reaches are released at
  P+1 or later and promoted by a transaction at P+3 or later, which opens only after P+1 installs and
  moves `published` under that lock, while the observer's own state lock does not exclude the writer.
  When the pass could not open the newer view from memory, `MountState::observing` names its superblock,
  the pin is of that generation, and the misses are fetched through a store of that view, dropped after
  the fetch, because the installed view's cache can answer an address the newer tree reused (review M3).
  `check_durable_roots`, scrub batches and `snapshot_status` copy and pin the newest superblock in one
  step (`pin_view`, `pin_newest`).
- **Touch stamps.** A pass records the inodes it read whose stamps are pending and leaves them pending. Its
  operation applies them afterwards in an `apply_touches` step, and only getattr, whose answer reports the
  times, passes again; open, read, readlink and the rest keep the first pass's answer.
- **The publication hold.** `PASS_HOLD` is 4. A reader past it holds a count on its `DeviceMounts`
  that the writer's freeze checks under the state lock, and its release wakes the writable mount's
  commit signal, which the constructor registers there, because a read-only mount's reader has to hold
  off a writer on another mount (review M2 on #3310). The host check publishes a commit that moves the reader's
  block on each of its passes, and the reader finishes within the hold and one more pass.
- **readdir's per-pass buffer.** A pass collects up to 64 KiB of entries, counted as name bytes plus 24
  (at least their getdents64 record size), and the sink sees them once the pass completes. A sink that
  takes a whole batch gets the next one from the batch's last cookie, unless a namespace change
  (counted in `MountState::metadata_edits`: a `finish_metadata` edit, a front-end create or unlink, or a
  read-only mount's adopted publication, #3625 review M1) landed since the call's first batch: then
  the call returns at the batch boundary, because getdents64 appends a call's batches into one reply and
  a rename between them would show both names (review M6 on #3310). `vfs::names::parent_name`, which
  scanned a directory with one readdir call, resumes from the returned cookie until it finds the name or
  a call returns no entries.
- **A generation view's reads are passes of its writer** (getattr, open, lookup, parent, readdir,
  readlink and read), because a view reads its projected root under the writer's state lock.
- **An empty read leaves atime alone.** A read at or past EOF, or into an empty buffer, does not touch
  the inode, as before E2.5, where it returned ahead of the touch.
- **xattr get and list run as passes too,** because they are read-only and read cold nodes as getattr
  does.
- **Allocation-time promotion.** `Transaction::reserve_extent` promotes PENDING space when the free index
  has no fit, inside tree edits that take no bound argument, so the transaction's carried `SpaceState`
  holds a shared cell with the device's oldest pin, which the pin table updates; `promote_pending` and
  `Quarantine::promote` also take the bound as an argument.
- **C1 is retired.** `mount_exclusion.rs` asserted that a holder's cold read runs under the mount
  exclusion, which I7 removes; `a_cached_stat_completes_while_a_reader_waits_on_the_device` replaces it.
- **The fixed interleaving.** Reader A's first device request is its file's cold data, since the gate
  stops a thread's first request whatever it reads.
- **Reuse past the horizon.** On the old tree the check is red because reader A holds the state lock in
  the device, so P+1 cannot install; it is not red on `promote_pending` itself, because the old tree has
  no reader outside the lock. With the pins, the released block is still outside FREE in the durable
  space tree after P+4.

**Writers and the commit worker (§7.3).**

- **Who the worker is.** The kthread records its thread token when it starts, and the host's worker
  stand-ins (`measurement::as_worker`, used by `sync_generation`, `service` and `service_at`) record
  theirs.
- **The reservation-pressure publication parks too.** `reserve_with_pressure` published inline on a
  foreground thread when space ran short, which would have taken the PublishToken, so a foreground caller
  sets the reservation-pressure flag, wakes the worker and parks on commit progress.
- **With no worker running** (before `init_service`, or after shutdown stops it) the caller publishes the
  generation itself, as before, because there is no worker to park on.
- **The worker's deferral.** When another publisher owns the detached generation, admission on the
  worker returns EAGAIN with `worker_deferred` set, and `commit_due` keeps the mappings' dirty custody as
  it does for ENOMEM, because admission has no other channel back to the worker's loop.
- **Showing the worker case is reached.** The worker check asserts that the owner published at the full
  budget (two publications in one pass) and that the deferring worker left its mapping dirty, instead of
  running a variant that deadlocks, because a deadlocking check can report only by timing out. The
  owner case passes on the tree before the fix, because it guards behaviour the change keeps (the owner
  publishes inline at the full budget); the other-publisher case is the check that fails there (review
  M8 on #3310, answered without a change).
- **The contender spin stays a retry.** `MountLock::lock` has no error channel, so a context the park
  refuses keeps its receipt and retries, as E2.3 kept its halts.

**The 7.3a rows.**

- **Partial-page edits.** The edit attempt itself is the no-wait pass: `DirtyPages::write` and `shrink`
  prepare their pages before changing the dirty map, so an attempt refused for a cold page leaves the dirty map unchanged and
  returns its grant. The writer stages the page, verified against its REF checksums, and repeats its
  admission; a staged page is used only while the extent still names the same blocks and checksums.
  Mapped writeback's EOF page takes the same path, and each of its attempts copies the resident mapped
  pages over its private buffer under the lock (`FileMap::refresh_writeback`) before it edits, because a
  write that completed meanwhile copied its bytes into those pages under the same lock (review C1 on
  #3310).
- **A partial truncate's tail lookup** (whether an extent backs the new EOF page) is a no-wait pass in a
  strict scope (`tail_backed`); a cold node is staged before anything is reserved and the admission
  repeats, because the lookup is not a tree edit (review M5 on #3310). `mapping_io`'s inode read and
  open run as passes for the same reason.
- **The PublishToken** is `MountLock::uncounted`, the same sleeping exclusion with no I7 count. A mount's
  constructor takes it through recovery and root selection, because recovery can publish orphan
  reclamation and the mount is not published yet. The newest published superblock moves to its own
  spin-locked copy. A writable recovery's orphan commits take `recover::Readers`: their transactions are
  bounded by the device's oldest pin, and each commit's superblock is published before the next opens,
  because a read-only mount of the device can be reading through them (review M4 on #3310).
- **Selection.** `DeviceMounts::selection` becomes a per-root marker. A delete and a snapshot rename mark
  their root under the state lock, hand the mark to `MountState::marked` with the generation that carries
  the change, and sync with no lock held; that generation's install drops the mark, and an abandoned
  publication, which fails the mount, clears them, because a sync that returns EINTR must not let a
  constructor claim a root a queued delete still removes (review M7 on #3310); a constructor, a generation view or a
  staging attach that would select a marked root fails with EBUSY. Detach takes no marker, because the
  staging tree's own claim already refuses a delete. A constructor checks the marker after claiming its
  root and while it holds the token, so a delete either sees the claim or the constructor sees the mark.
- **The durable-root probe repeats.** The pin keeps the generation's nodes, but its superblock's ring
  slot can be rewritten once two later commits publish, so a failed probe is repeated, up to three times,
  while the durable generation moves.
- **Scrub progress.** While a batch walks with the lock released, SCRUB_STATUS reports the progress the
  batch saved when it left.

**bbench.** The before series is `e2-5-before-eee7edc9-20261128` (31 Breenix rows measured) and the after
series is recorded at the PR's head on the same base; the PR body has both.

#### E2.5 follow-up: reuse resident runs across passes

A no-wait pass used to copy a resident run and discard its identity. If serving
a cold run with the mount lock released evicted that resident run, the next pass
requested it again. The host check warms the tail of a sparse file in a
one-block cache, then reads from the cold start through the tail. The cold read
evicts the tail after the first pass copies it, so the old code issues two
device requests for a read with one cold run. The frame-fill check evicts a
resident tail at the first copy into the frames and checks both requests and
page outcomes.

- **DEV-39(2) detail.** Keep the identity of a verified resident run along
  with the runs read with the lock released, because the caller's buffer and
  fill frames already own those bytes even after eviction.
- Keep REF checksums inline in the run record because the 64 KiB device run
  limit bounds their count and recording a resident run needs no extra allocation.
- The retry checks the current file range, device blocks and REF checksums
  before reusing the bytes. Each pass begins by discarding the runs the
  previous pass did not reach, including on a read-only mount whose pass
  lost the pin race and passes again without fetching. Node reads keep their existing generation pin and cache
  rules. The I7 guard and the four DEV-53 exceptions retain their existing
  scope.
- A read-only pass can stop in `observe_publication` because the newer
  view's metadata is cold, before the operation's own pass and its restart
  run. The data runs the operation still holds then belong to the previous
  view, so `passes` fetches data only when the operation ran in that pass.
  The next pass that runs restarts from the last pass that wrote the buffer.

### E2.6: lock types and the validator

- **6a.** `sync::{SpinLock, IrqSpinLock, SleepLock, SleepRwLock}`, with `IrqSafeMutex` and `MountLock`
  becoming instances. The §4.2 validator. A structure guard bans `spin::Mutex` and `spin::RwLock` outside
  `kernel/src/sync/`, with an allowlist holding today's 126 files.
- **Before per-CPU init.** Some of these locks are taken before the per-CPU area exists. ARM64 runs
  `drivers::init()`, which sets up the VirtIO MMIO network queues behind `IrqSafeMutex`
  (`kernel/src/drivers/virtio/net_mmio.rs:433-474`), at `main_aarch64.rs:998`. `per_cpu_aarch64::init()`
  runs later, at `:1262`. Both architectures' `preempt_disable` assert that per-CPU init has happened
  (`per_cpu_aarch64.rs:728-743`, `per_cpu.rs:1026-1031`). So a guard that always raised the depth would
  break the ARM64 boot as soon as `IrqSafeMutex` became an `IrqSpinLock`. The rule: <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - before per-CPU init there is one CPU, no scheduler and nothing to preempt. A `SpinLock` or
    `IrqSpinLock` guard then masks interrupts as usual but leaves the depth alone; <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - each guard records whether it raised the depth, and its drop lowers the depth only if it did. A lock
    taken before per-CPU init and released after it therefore cannot underflow the count;
  - the validator records pre-init acquisitions under the class's name with no CPU attribution.
  This leaves today's boot order unchanged. E2.6a does not move driver init.
- **6b onward.** Migration by subsystem (drivers, fs, net and socket, ipc, memory, process, gpu). Each PR
  shrinks the allowlist and is safe alone, because a preempt-raising lock excludes what a raw one does and also keeps its holder on the CPU.
  The x86 ISR lock inventory (§4.3) lands with the driver migration.
- **Tests:**
  - host tests of the validator: an inverted pair is flagged; a class taken in IRQ and with interrupts on
    is flagged; a `SpinLock` across `park::wait` is flagged;
  - host tests that each guard raises and restores depth and mask in order;
  - host tests of the pre-init rule: a guard taken with per-CPU state absent masks and does not touch
    the depth; one taken before init and dropped after leaves the depth at its value from before the
    acquisition;
  - the structure guard, red on today's tree.
- **Risk retired.** A preempted holder with its contender spinning on the same CPU (#1394's class). Locks
  shared with ISRs without masking, which E2.7 needs gone first.
- **Rows.** No row is predicted to move.
- **Boot.** 6a and most of the migration PRs need none: the migration is mechanical, and the validator
  carries the runtime evidence into the final run. The drivers PR is the exception. It converts the locks
  that ARM64 takes before per-CPU init, and which locks those are is a property of the real boot order
  that the host tests do not see. So it gets one ARM64 QEMU boot with the standard boot test. <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->

#### E2.6a as built: deviations (ruling DEV-39(2))

The builder resolved these details against the code. Each has one sentence of reason.

- **The allowlist holds 126 files, by a different count.** The guard
  (`tests/sync_lock_types_structure.rs`) blanks comments and strings and also reads `use spin::{..}`
  groups. On this PR's base it found 127 files, and 6a removes `irq_safe_mutex.rs`. A textual grep sees
  prose and misses grouped imports, so it is not what the ratchet should count.
- **An `IrqSpinLock` release does not drain softirqs on x86.** It lowers its level through a new
  `per_cpu::preempt_enable_no_softirq` (the Tier-2 file, in a commit of its own). Its section ran masked,
  so no interrupt arrived inside it for `irq_exit()` to defer work from. Draining there would run handlers inside a caller's own
  masked region at depth 0, for example under `arch_without_interrupts` in `task/process_task.rs`, where
  an `IrqSafeMutex` release did not run them before. `SpinLock` keeps `preempt_enable`'s drain. ARM64's
  `preempt_enable` does not drain.
- **"Per-CPU state absent" is per CPU on ARM64.** `depth_ready` also requires this CPU's TPIDR_EL1,
  because `PER_CPU_INITIALIZED` is one machine-wide flag and a secondary CPU installs its base later.
  x86 loads its GS base in `cpu_init` before it takes a lock.
- **A class is a construction site.** It is the `#[track_caller]` `Location` of the lock's `new`,
  cached in the lock as an index, which gives "its static, or its type's field" with no annotation at the
  31 `IrqSafeMutex` files. An edge from a class to itself is not recorded: nesting two locks of one site
  (two sockets, two ports) is ordered by the caller, and the design names no nesting annotation.
- **Held stacks.** Spinning locks go on a per-CPU stack, because they keep their holder on the CPU.
  Sleeping locks go on a per-thread stack (`ParkState`, testing builds), because their holder may sleep
  and move. Interrupt context does not consult the interrupted thread's stack, and NMI context is not
  checked: an NMI can land inside the validator.
- **"Taken with interrupts enabled" means held with them enabled.** An `IrqSpinLock` masks while held,
  and taking one in an IRQ and in a thread is its purpose, so the IRQ-safety rule applies to `SpinLock`
  and sleeping classes.
- **A sleeping acquisition is a park.** Taking a `SleepLock` or `SleepRwLock` while a spinning lock is held
  is flagged like `park::wait`, because §4.4's condition 4 is "a call that may park" and an uncontended
  acquisition would otherwise hide it.
- **A release of an exclusive lock wakes one contender, and none that need not come.** With twenty writers
  on one mount, waking each of them at each release was nine tenths of the CPU time. A contender looks at the
  lock for 20 microseconds before it parks, two at a time, and a release wakes the one that sleeps longest only
  when nobody looks, or when that one has waited half a millisecond (`sync/sleep_lock.rs`, `hand_on`).
  `SleepRwLock` still wakes each, for a release of it can admit several.
- **A woken contender is passed over once.** A new contender or a `try_lock` may take the lock before the one
  that the release woke gets to it. That one then waits in a row of its own, and the next release gives the lock
  to that row without freeing it, so nobody can take it in between (`SleepLock::wait_to_be_given`).
- **Receipts.** `IrqUnsafe` and `SpinAcrossPark` are recorded once per class and a cycle once per edge,
  in a ring of 64 (`sync::validator_receipts`). As with the park receipts, no kernel code reads them out
  yet. <!-- claim-lint:ok: a grep of kernel/src finds 0 callers of park::receipts or sync::validator_receipts at this PR's head. -->
- **The validator runs only with `feature = "testing"`.** Other builds keep the 16-byte class in each lock
  and empty hooks.
- **`MountLock` wraps `SleepLock`, not an alias.** BreenFS's edit custody (`protect_edit`) and the host
  I7 instrumentation stay with the mount lock. The mount state and the `PublishToken` are separate
  validator classes. `SleepRwLock` prefers a waiting writer, so a reader may not take it recursively.
- **Kept checks moved with the code.** `tests/teardown_structure.rs` pinned `IrqSafeMutex`'s release and
  mask order in `irq_safe_mutex.rs`. `tests/gpu_x86_irq_gauge_test.py` spliced that file into its
  fixture. `tests/breenfs_mount_lock_test.py` pinned the park and release in `mount_lock.rs`. Each now
  pins the same property where the code lives, in `sync/`, as §9 allows when a name changes.
- **Left for 6b.** The x86-only `crate::spinlock::SpinLock`, which only its own preemption test uses,
  is not a spin-crate lock and is not on the guard. It goes when 6b retires the raw types.
- **The boot.** 6a converts `IrqSafeMutex`, which ARM64 takes before per-CPU init (the VirtIO network
  queues), and raises the depth in the 31 files that use it. That is the boot-order property this
  section gives the drivers PR a boot for, so 6a gets the one ARM64 QEMU boot with the standard boot
  test instead.

#### E2.6x review corrections (ruling DEV-39(2))

- Sleeping guards are thread-bound because the acquiring thread owns the validator entry even if it
  migrates to another CPU, and sharing a guard requires `T: Sync` because the guard exposes `&T`.
- Blocking sleep acquisitions fail before the first attempt in hard IRQ because even an uncontended
  fast path would otherwise allow a call that could deadlock on the interrupted holder.
- Testing kernels record `IrqRestoreWhileHeld` before restoring an enabled interrupt state during
  IRQ guard drop, so callers can locate violations of reverse drop order without changing the mask
  protocol.

`MountGuard` inherits the sleeping guard's bounds. `SleepRwLock` already requires `T: Send + Sync`
to share the lock itself. `SpinLockGuard` and `IrqSpinLockGuard` already prohibit ownership transfer
and require `T: Sync` for shared access. `IrqSafeMutexGuard` aliases `IrqSpinLockGuard`.
The host checks in `tools/sync-host-tests` exercise the guard bounds, hard IRQ refusal, and the
out-of-order release receipt.

### E2.7: x86 syscalls with interrupts enabled

- **Scope.** §4.3. This is a Tier-1 edit to `syscall/handler.rs`: the interrupt enable after custody is
  open, in a commit of its own. The PR body gives the Tier-1 explanation CLAUDE.md requires. The fork
  unmask goes in a separate commit.
- **Tests:**
  - a structure test pinning the entry order (frame saved, custody, interrupts enabled) and that the exit
    still masks before the reschedule check (`entry.asm:117`);
  - the x86 ISR lock inventory as a structure test: each listed ISR module locks only `IrqSpinLock`s.
- **Risk retired.** The whole-syscall interrupt blackout on x86.
- **Rows.** No QEMU row, since ARM64 already works this way. On the R240: `ssh.round-trip`, `network.*`
  and `disk.*` under concurrent syscalls.
- **Boot.** The change is x86-only, and x86 QEMU is not used (DEV-31(2)). Its boot evidence is the coordinator's
  kernel-only flash, with a staging boot and an SSH check (§12, Q1).

#### E2.7 as built: deviations (ruling DEV-39(2))

The builder resolved these details against the code. Each has one sentence of reason.

- **The ISR locks move in E2.7.** §8 puts the x86 ISR lock inventory with E2.6b's driver migration, which has not
  landed, so E2.7 takes the inventory itself and converts the six raw locks it found to `IrqSpinLock`: virtio-sound's
  `SOUND_DEVICE`, `ctrl_queue` and `tx_queue`, virtio-blk's `engine` and `BLOCK_DEVICES`, and the PS/2 decoder,
  because the interrupt enable must not land while an ISR can wait on a lock its own CPU's syscall holds.
  `SOUND_DEVICE` was the one held unmasked by thread-side callers (`init`, `is_initialized`, the `sys_audio_*`
  paths) and locked with a blocking acquisition from IRQ 10/11.
- **The inventory's shape.** It is a table in `tests/sync_lock_types_structure.rs`: the functions each x86 ISR
  reaches, read with their same-file callees by unqualified name, methods listed by name, and the 8 lock
  acquisitions in that text, which must equal the table. Three checks keep the root list complete: each `set_handler_fn` gate in
  `interrupts.rs` is a listed root or a classified exception, each MSI registration in `kernel/src` is listed, and
  each `crate::drivers::` call in the read text reaches a listed function. A source scan cannot resolve method calls,
  and this shape names the methods it reads instead.
- **Where the inventory stops.** It reads the x86 side (the x86 handlers, x86-only drivers and x86 arms, plus the
  shared drivers x86 wires: AHCI, NVMe and xHCI) and stops at the shared services an ARM64 interrupt also calls
  (the scheduler's wake paths, the event queue, softirqs, the input core and TTY, `Completion`), because §4.3's
  premise is that ARM64 syscalls already run with interrupts enabled over that code.
- **One raw lock stays.** `interrupts::PICS` is try-locked by `irq::eoi`, which writes the 8259's EOI ports directly
  when the lock is busy, so it cannot wait on the interrupted syscall. It is used only without a local APIC and is
  declared in `interrupts.rs` (Tier 2). The table records it as `TryWithFallback`, and E2.6b converts it with that
  file's other raw locks.
- **The dispatch path is pinned by its gate.** `check_need_resched_and_switch` returns at its depth gate before any
  scheduling decision when it interrupts a braked syscall (checked in the same file), so its scheduler and process
  locks are not inventoried. The scheduler's locks are held with interrupts masked by their own API
  (`tests/teardown_structure.rs`'s scheduler-lock census).
- **What the inventory leaves out.** Synchronous exceptions (#PF, #GP and the other 8 classified gates) run at the
  instruction that raised them, in that instruction's context, so the syscall's interrupt mask does not change what
  they find held. Log records written from an ISR's failure arm (COM1 receive overflow, `generic_handler`) go to the
  x86 logger, whose ring lock is taken with interrupts masked at its sites in `serial.rs`; E2.6b migrates it.
- **The park baseline flag.** `park::enter_syscall` now records an unmasked baseline on x86 too, in a commit after the
  Tier-1 one, so no tree has unmasked baselines with masked syscalls. The flag stays until E2.11 deletes the
  baselines. `tools/park-host-tests` keeps its masked-baseline rows, because they drive `park_core::classify` and
  `park::wait`'s restoration of a masked entry, which remain.
- **One check file for the order, the flag and fork.** `tests/syscall_entry_order_structure.rs` also pins the
  unmasked baseline and the fork copy's lack of an explicit unmask, so the PR's first commit is red on each change.
- **The return path.** After the dispatch, `rust_syscall_handler`'s signal delivery, TSS write and `irq_log` flush now
  run with interrupts enabled. The brake still holds, so the syscall cannot migrate, and E2.10a still removes the TSS
  writes (§4.5).
- **No boot in the PR.** The code changes are x86-only (`park::enter_syscall` already stored false on ARM64), so no
  ARM64 boot can reach them, and x86 QEMU is not used. The x86 evidence is the coordinator's next R240 kernel-only
  flash through the one-reboot path.

#### DEV-61: the AHCI driver's locks move ahead of E2.6b (ruling DEV-39(2))

The R240 trial kernel c2e39f77 stalled before init. Its NMI RIP, symbolized against a rebuild at metal-build's clone
path, is the spin loop on `PORT_IO_LOCK[0]` in `begin_port_io`. There `boot_storage`, braked and pinned to CPU 0,
spun behind the watchdog feeder, which is pinned to CPU 0 at depth 0. The feeder had been preempted holding the raw
lock between `setup_cmd_slot0`'s release of `PORT_POLL` and its PxIE restore, so its finished command raised no
interrupt and its own timeout could not run. This is #1394's class (§4.1). The lane resolved these details against
the code:

- **The driver migrates now.** `PORT_IO_LOCK`, `AHCI_CONTROLLER` and `PORT_DMA` become `sync::SpinLock` ahead of
  E2.6b's subsystem order, and `drivers/ahci/mod.rs` leaves the raw allowlist, because E2.6b has not landed and
  DEV-61(2a) holds x86 flashes of main until this lane's.
- **No separate PxIE bracket.** `setup_cmd_slot0` has four runtime callers. Read, write and flush hold
  `PORT_IO_LOCK` across the gap, and IDENTIFY after a reset holds `AHCI_CONTROLLER`. Attach-time IDENTIFY runs
  braked on x86 and in early boot on ARM64. A depth guard of its own would repeat what those callers already hold.
- **`setup_identify` takes the caller's context.** `own_command_io` reads the depth these locks raise, so its
  callers classify before taking any AHCI lock instead of inside `setup_identify`.
- **The overdue scan is x86's.** DEV-61(2b) asks that a command its waiter does not retire still time out. The scan
  runs on an unpinned kernel thread that x86 starts at attach, once the scheduler dispatches. ARM64 attaches in
  early boot and is not this lane's target (DEV-31), so the scan is compiled for x86 only.
- **The scan retires only what the HBA has finished.** A command still running is reported, as
  `AHCI_COMMAND_OVERDUE`, and stays armed, because AHCI 1.3.1 6.2.2.1's stop and reset need a context that may wait
  for the port, which is the owner's.

### E2.8: the address space off PROCESS_MANAGER

- **Scope.** §5.1.
- **Tests:**
  - a host model of the address-space lifetime: a fault holding a reference across a concurrent munmap
    and an exec teardown frees frames only after the last reference;
  - a host model of the fork copy: a parent fault during the copy does not sleep and does not install
    an entry, and refaults until the copy ends (today's behaviour, now under the mapping lock);
  - a structure test that no E2.8 fault path calls `park::wait` or takes the mapping lock with a
    sleeping acquire;
  - a structure test that the fault paths in `interrupts.rs`, `arch_impl/aarch64/exception.rs`,
    `memory/anon_map.rs` and `memory/file_map.rs` do not name PROCESS_MANAGER, `poll_manager` or
    `find_process_by_cr3*`;
  - a structure test that signal-frame writes are not reached under PROCESS_MANAGER;
  - page-table updates under the new locks in `tools/pagetable-host-tests`.
- **Risk retired.** Faults on different CPUs serialising on a lock that dispatch also takes (R12). The
  linear root scan (T6). Signal frames written with interrupts masked under PROCESS_MANAGER.
- **Rows.**
  - `memory.anonymous-touch`, 2.57x today, should move most: each first touch currently scans for the
    process under PROCESS_MANAGER twice.
  - `memory.driver-touch` (3.87x).
  - `memory.malloc-4t` (602x) only in part: libc's owner word dominates it until Phase 1.3 and E7.
  - `process.fork-exec`.
- **Boot.** One ARM64 QEMU boot: the new fault path runs on real exception entry.

#### E2.8 as built: deviations (ruling DEV-39(2))

The builder resolved these details against the code. Each has one sentence of reason.

- **A mapping-lock holder runs at a raised preemption depth.** `MappingRead` and `MappingWrite` raise it
  after the acquisition (which may still park) and lower it after the release, because a fault taken with
  interrupts masked polls for the lock in E2.8 and may not wait for a holder switched out on its own CPU.
- **A kernel-mode fault is not held off by a waiting writer; a user-mode fault is.** A kernel-mode fault
  takes the mapping lock with `SleepRwLock::try_read_ahead_of_waiters` (`AddressSpace::fault_mapping`),
  and a user-mode fault with `try_read` (`fault_mapping_or_yield`). A busy lock refaults on both
  architectures, with no loop around the bounded try. The reason: a waiting writer has parked and may be
  queued on the faulting CPU, which a syscall's user copy (run with preemption held) cannot yield, while a
  user-mode refault returns to user mode, where that CPU can switch to the writer.
- **Exclusive sections are today's PROCESS_MANAGER sections.** mmap, munmap, mprotect, brk, madvise, mlock,
  the shm and window mappings and the fork copy hold the mapping lock over exactly the sections that held
  PROCESS_MANAGER, sections that do not sleep and do not touch user memory through the hardware; mmap's file population and
  brk's frame zeroing still run with no lock held.
- **The stack bounds and the memory-lock records sit under the page-table lock.** A stack-growth fault holds
  the mapping lock only shared and moves the stack bottom and records new locked pages, so those fields are
  covered by the page-table lock it takes.
- **A stack-growth fault checks RLIMIT_MEMLOCK without the root exemption.** The fault reads no process row;
  the syscalls read the exemption from the identity the row publishes to its thread
  (`Process::publish_identity`), and the default limit is unlimited.
- **A row count, not the reference count, decides retirement.** `AddressSpace::leave_row` under
  PROCESS_MANAGER tells the last row, which takes the table out for the existing reclaim receipt, because a
  terminated thread's copy in its zombie row could otherwise hold the last reference until the row is
  reaped, and the reap waits for that receipt.
- **The last row moves the VMAs into the retiring table under PROCESS_MANAGER with a spinning try.**
  `AddressSpace::retire_tables` takes the mapping lock with `try_write` in a loop, not a sleeping
  acquisition, so file bindings keep their custody until the root retires and System V attachments end at
  exit, as before; no thread runs on the space any more, and its other holders hold it briefly, at a raised
  depth, and take no PROCESS_MANAGER. The try's guard releases with a deferred wake
  (`SleepWriteGuard::release_deferred`, through `WaitQueueHead::wake_up_deferred`), so a parked contender
  is not woken through the scheduler lock under PROCESS_MANAGER. This is used instead of the plan's
  teardown after the release, because exit and exec hand the retired table to the reclaim receipt they
  build under PROCESS_MANAGER.
- **The in-kernel fork fixtures fork under PROCESS_MANAGER.** `fixture_fork_memory` only tries the parent's
  mapping lock and fails the fork when it is held, because those fixtures may not release the lock they
  fork under.
- **File-page revocation finds a binding's space through PROCESS_MANAGER.** Each section picks its binding
  under `MapState`, finds the space with no cache lock held (`live_space`, which also finds a CLONE_VM
  sibling's), then takes the page-table lock before `MapState`, as the lock order requires.
- **Faults raise their signals in the architecture handlers.** The resolution paths return the outcome and
  name no PROCESS_MANAGER; the handler raises SIGSEGV or SIGBUS under the process manager only when a user
  access cannot complete, which a resolved fault does not reach.
- **Signal frames are planned, written and committed.** Delivery chooses the signal and copies its siginfo,
  action, alternate stack and mask under PROCESS_MANAGER (`FramePlan`), writes the frame with the nofault
  copy after releasing it, then takes it again to commit: the signal is taken and the handler entered only
  if the row still delivers the same signal with the same action, because a frame written outside the lock
  may race a new signal or a sigaction, and an uncommitted frame below the stack pointer is harmless.
- **Two of the structure checks are guards, not check-first reds.** `fault_paths_do_not_sleep` passes on
  the parent, whose fault paths did not sleep either, and `the_fault_try_never_parks` reads a file the
  parent lacks; the other five fail on the parent on the property, because the parent's fault paths name
  PROCESS_MANAGER and the frame checks find its writers by the user-memory write they reach. The plan asks
  for the no-sleep test as a guard of E2.8's rule, and the host checks drive the try's behaviour.
- **Checks that pinned the moved code moved with it.** The structure and fixture checks that read
  `Process::page_table`, `inherited_cr3`, `transfer_address_space` or the row's mmap fields now read the
  same property where the code lives (`memory::address_space`, the exec swap, `fixture_fork_memory`).
  `tests/fork_shared_address_space_test.py` drove the owner-row hand-off (`transfer_address_space`), which
  E2.8 removes; the shared object's row count replaces it, checked in `tools/pagetable-host-tests`
  (`a_clone_vm_row_keeps_the_space_until_the_last_row_leaves`).
- **The nofault copy resolves what needs no wait.** `write_user_bytes_nofault` (now on both architectures)
  lets the fault handler resolve copy-on-write, first touches and stack growth under the address space's
  locks, and takes the fixup only when the mapping lock stays busy past its bounded try, because the table
  copy it replaces (`anon_map::prepare_write`) resolved those pages under PROCESS_MANAGER.
- **Merged with E1-13 (#3371).** E1-13 made fork, clone, spawn and exec refuse allocations before
  publication and moved exec's refusals before its point of no return; where its steps meet E2.8's
  address space, these choices were made:
  - *exec's new space is allocated by its preparation.* `hold_exec_room` takes the `SpaceSlot` that
    E1-13's lifetime record held, because E2.8's `reserve()?` in the commit ran after the descriptor
    table was unshared, a refusal past the point of no return. It reserves one superseded-root entry,
    since `hand_off_address_space` moves no row's roots (`old_roots_on_address_space` and
    `fallible::merge_reserved`, whose only caller was the heir merge, went with
    `transfer_address_space`, and so did `lifecycle_sweep.rs`'s case for the helper).
  - *A fork child's scheduler copy takes its space at publication.* E1-13 clones the scheduler's copy
    of the child thread before `publish_child_memory` builds the space, so `publish_fork_child` gives the
    copy the published `Arc`; without it the child's first fault would find no space.
  - *clone joins the space's rows after its last refusal.* E1-13's refusal of the scheduler copy came
    after E2.8's `add_row`, and a refused clone drops its row without leaving the space, so the join
    moved beside the row insert.
  - *The legacy `exec_process` bodies look the row up with `expect`.* Their `ok_or(...)?`, validated under
    the same PROCESS_MANAGER hold, sat after E1-13's transfer marker and now sits between the unshare and
    the commit, where E1-13's check forbids a refusal.
  - *E1-13's checks follow the moved steps.* `e1_13_lifecycle.rs` names `.finish_into(space_slot)` where
    it named `self.transfer_address_space(`, and `address_space::reserve(` where it named
    `AddressSpaceLifetime::new()`; its old-root check reads E2.8's hand-off. Two checks were added for
    the fork copy and the clone join. Against the merge commit, 7 of the file's 21 tests fail on these
    properties.
  - *`tests/fork_shared_address_space_test.py` stays, retargeted.* E2.8 had deleted it with the
    hand-off it drove; E1-13 had edited it to follow `begin_fork`'s fallible copies, which no other host
    test calls. It drives `begin_fork` through the shared `Arc` and checks that a refused thread copy
    takes no PID or claim; the hand-off case stays with the row count.
- **A child's row takes its inherited limits before its space is built (#3375 review).** The space
  enforces RLIMIT_AS, RLIMIT_DATA, RLIMIT_STACK and RLIMIT_MEMLOCK from `Mapping::limits` while getrlimit
  and setrlimit use the row's `limits`, so `Process::try_fork_child` makes the fork child's copy, spawn
  takes `SpawnInherit::limits` before `Mapping::new`, and `publish_child_memory` publishes the space with
  the row's `Arc`; `copy_process_state` and `finish_build` no longer replace it, because they run after
  the mapping exists. `tests/subreaper_reparent.rs`, which compiles `try_fork_child` against stand-ins,
  gains a stand-in `Limits` and checks the child's copy.

### E2.9: restartable sleeping faults

- **Scope.** §5.2, and the return-to-user continuation for signal frames (§5.1). The continuation lands
  in this PR, before or with the first fault that may park. The interrupt- and exception-return paths
  stop writing frames in the same commit.
- **Tests,** as host fixed interleavings, each red on the old code, which returns `Resolved` without
  sleeping. They run against production code through a seam. E2.8 has already put the fault's lookup
  behind the `AddressSpace` object. E2.9's first commit factors the resolution step into
  `resolve_fault(as, addr, access, ctx) -> FaultOutcome`, which both architectures' fault handlers call,
  with no behaviour change, and `tools/pagetable-host-tests` drives it with a test `AddressSpace`. On
  the pre-change tree that function answers a contended or waiting case with today's `Resolved` and an
  immediate refault, which each case below observes as its red result:
  - a fault sleeps behind a munmap holding the lock exclusive; after the wake the VMA is gone, the result
    is SIGSEGV, and no stale entry is installed;
  - a fault sleeps; mprotect changes the protection; the retried access gets the new protection;
  - a fault sleeps during a fork copy, and no entry is written into the copying address space before the
    copy completes;
  - SIGKILL during a fault's sleep: the thread exits, and no entry is installed. The same during a
    kernel user copy: the syscall returns EFAULT and unwinds;
  - completion before registration: a fill completes, or a munmap ends, after the fault drops
    `as.mapping` and before it registers. The wait ends as `Condition` without sleeping, and the retry
    sees the new state;
  - a failed park: waiter reservation fails, and the fault fails as permanent and does not re-execute;
  - an allocation that reclaim reports it cannot satisfy: the fault ends in SIGBUS after a bounded
    number of waits, and the retry counter shows the count;
  - a VMA replaced at the same address while the fault sleeps: the retry finds the new mapping's
    identity and does not install the old one's page;
  - two faults on one page: one frame, and the second fault sees it;
  - an atomic-context user access that would need to wait takes the EFAULT fixup and does not park;
  - a signal posted during an interrupt taken in user mode: the interrupt return sets `user_work` and
    writes no frame, and the continuation writes the frame. With the user stack page absent, the
    continuation's write faults, parks and completes. A structure test pins that the interrupt- and
    exception-return paths on both architectures do not call the frame writer;
  - ARM64 exception return, as a kernel test in the testing feature driven by fixed points, since
    the effect is the hardware's `eret`. Inside a syscall, a user copy faults at EL1. At a named point
    after the fault unmasks, the test overwrites this CPU's `user_rsp_scratch` as a nested IRQ would.
    The fault then parks and is woken on a second, named CPU. The test checks that the syscall resumes
    on its own stack with its locals intact. A second case takes the same fault inside an
    interrupts-masked section, using the nofault copy, and checks that DAIF.I and DAIF.F are still set
    after the return. Both are red on today's epilogue. A structure test pins that the sync epilogue's
    EL1 return does not load SP from the per-CPU slot outside the idle redirect, and that the epilogue
    clears no DAIF bit on an EL1 return.
- **Risk retired.** Faults that cannot wait, which T1 names as the reason for R1, R6 and R12. The busy
  refault loop (T8). It also unblocks E3's lazy mmap.
- **Rows.** `memory.anonymous-touch`, `memory.driver-touch` and `memory.malloc-4t` under contention.
  `memory.driver-mmap` waits for E3.
- **Boot.** One ARM64 QEMU boot of the cases that fault: restart depends on the hardware's exception
  return.

#### E2.9 as built: deviations (ruling DEV-39(2))

The builder resolved these details against the code. Each has one sentence of reason.

- **The seam's shape.** It is `AddressSpaceCore::resolve_fault(env, from_user, mode, lookup) -> Resolution`,
  with the lookup a closure run under the mapping lock shared and a `FaultEnv` for the park, and
  `memory::fault` maps `Resolution` to the handlers' `FaultOutcome`, because the address, the access and
  what to look up (copy-on-write, stack growth, anonymous, shared-memory and file pages) are each
  architecture handler's, while the protocol is common and compiles on the host unchanged.
- **The restart runs inside `resolve_fault`.** After a wait the fault takes the lock again and repeats the
  whole lookup from the start, instead of returning for the access to re-execute,
  so the retry count and the memory-wait bound survive the restart.
- **One wait target for the mapping lock and the mmap still installing.** A busy lock and a page of a VMA
  whose population is in flight (`Vma::reservation`, #3232's window between population and bind) both
  park, Killable, on the space's change sequence (`sync::Progress`, moved after each exclusive release),
  because the mmap installs each batch in an exclusive section, so one sequence covers both without a
  per-lock kill path.
- **Atomic faults keep E2.8's bounded try** rather than one try, because that is the behaviour E2.8
  recorded and its host checks pin.
- **A user-mode fault takes one `park::Braked` level before it unmasks**, so it runs in a syscall's regime
  (depth and baseline 1) and parks the way a syscall does, because an interrupt return could otherwise
  preempt a user thread in kernel mode at depth 0, a state the dispatch paths do not restore for user
  threads (`memory::fault::Regime`). The continuation does the same.
- **Only user-mode faults and the user-copy routine's faults sleep.** Other kernel accesses to user memory
  stay atomic, because they have no fixup to unwind through when a kill ends the wait.
- **Memory waits fail at once in the kernel.** E1 publishes no reclaim progress sequence, so the kernel's
  `KernelFaultEnv::reclaim` answers `None` and a fault with no frame ends as `OutOfMemory`, which E1's rule delivers as
  SIGKILL (not the plan's SIGBUS); a reclaim wait that cannot reserve its queue entry also ends as
  `OutOfMemory`. The host check drives the bounded waits (`FAULT_MEMORY_WAITS`) with a model reclaimer. <!-- claim-lint:ok: `None` is the return value of KernelFaultEnv::reclaim in kernel/src/memory/address_space.rs, not a count. -->
- **A kill ends a user-mode fault by refaulting with an interrupt armed** (x86's retry vector with no
  reschedule request, ARM64's wake SGI), whose return runs the continuation that takes the kill, because
  the ARM64 sync epilogue's return to EL0 makes no return-to-user check of its own. The `Regime`'s release
  arms it last, after it masks interrupts, because armed while the fault still had them enabled it could be
  taken in kernel mode, where no continuation runs (#3377 review).
- **A failed park on the space or a target refaults (#3377 review).** The plan's case says a park whose
  waiter reservation fails is a permanent failure; a wait on the mapping lock, on an mmap still installing,
  or on a target is `Busy` instead (E2.8's refault), and only a reclaim wait that cannot register is
  `OutOfMemory`, because the first three make their progress without a frame, and SIGKILL for a wait's
  queue entry would kill a process whose mmap already holds the frame the access needs.
- **A kill that loses the park word to a wake still ends the fault (#3377 review).** `FaultEnv` gains
  `kill_pending`, read when a wait ends `Woken` or `Advanced`, because a wake can win the park word ahead
  of a pending kill and the restart would then install an entry after the kill.
- **A kill in one of a handler's steps ends its later steps (#3377 review).** The steps (copy-on-write,
  stack growth, the mapping) run through one `FaultSteps` owned by the `Regime`, which answers `Killed`
  for each step after one ends `Killed`, because a killed kernel copy otherwise fell through to the next
  step, which could back the page and retry the copy instead of taking its fixup.
- **The file mapping's own retries keep their refault.** `file_map::resolve_page`'s busy `MapState` try
  and its pending size transition have no progress sequence yet; E3-11's page states give them one, and
  the page cache is lane A's.
- **The x86 continuation runs behind a Ring 0 redirect.** The timer's EOI and the user CR3 restore are the
  Tier-1 entry stub's last steps before IRETQ, so `user_work::redirect_x86` stashes the user context per
  CPU and points the IRETQ at `x86_user_work_entry` on the thread's kernel stack top, interrupts masked;
  the continuation returns to Ring 3 with its own IRETQ, because that runs it after the EOI without a
  Tier-1 edit. A thread a switch just dispatched re-arms the retry vector instead, because its
  return runs on another thread's stack, and that re-arm requests no reschedule
  (`scheduler::arm_user_work_x86`), because a request would let two threads that owe work pass the CPU
  between them with neither reaching its continuation (#3377 review). The continuation resumes user time
  before its IRETQ, because the interrupt return's `ReturnUserTime` saw the Ring 0 redirect and left the
  thread in system time (#3377 review).
- **x86 stages the signal frame's xstate image (#3377 review).** `fpu::export_signal` masks interrupts
  for its callback, so the image is copied there into a buffer reserved before it and written to the user
  stack after it, because a write inside the mask takes the nofault copy and cannot park.
- **The ARM64 continuation is called from `boot.S`'s `irq_handler`**, after `handle_irq` and before
  `check_need_resched_and_switch_arm64`, because inside the switch path the per-CPU switch state is in
  flight.
- **`user_work` is the existing return-work hint** (`Thread::needs_user_return_check`), and the masked
  exit's recheck re-arms an interrupt rather than looping, because a frame that could not be written
  leaves the hint set and a loop would spin with interrupts masked.
- **x86's syscall return keeps its own frame write** in `syscall/handler.rs`, a Tier-1 file, which already
  runs in task context and now writes through the faulting copy; ARM64's syscall return and its
  continuation share one writer, and the structure test pins that no interrupt or exception return
  writes a frame.
- **The signal raise keeps `fault_manager`'s bounded poll.** The `Busy`-returns-`Resolved` the plan lists
  is the resolution path's (`interrupts.rs:980` at f52fd83c), which E2.8 removed; raising the signal is a
  separate PROCESS_MANAGER section that a later class conversion can move.
- **The kernel tests are in the `boot_tests` registry**, which hosts the in-kernel tests, and are driven
  by an EL1 `brk` the probe handles (`arch_impl/aarch64/sync_return_probe.rs`), because a kernel test
  thread has no user address space to take a user-copy fault in; the epilogue under test is the same.
  The probe overwrites this CPU's `user_rsp_scratch` after it unmasks and parks, which is the stale-slot
  return without depending on a migration that cannot be forced for a parked thread.
- **One host case is a guard.** `an_atomic_fault_that_would_wait_does_not_park` passes on the seam,
  whose atomic answer was already `Busy`; the other 10 fail on it. The continuation's own checks are the
  structure test's, since it is a mechanism the PR adds.
- **The #3377 review's two behavioural checks are ARM64 kernel tests with a user address space
  (ruling DEV-102).** `caught_signal_frame_fault_parks_and_completes_once` (M7) and
  `nofault_copy_that_would_wait_takes_its_fixup` (M8), in `arch_impl/aarch64/user_space_probe.rs`, each
  create a process and run a probe as its main thread in kernel mode on its page tables, as the
  creating-dispatch probe does, because a kernel test thread has no user address space of its own.
- **Their wait is an mmap still installing its pages**, a private anonymous VMA with `Vma::reservation`
  set, which the test clears under the mapping lock exclusive, rather than a munmap holding that lock,
  because the exclusive guard raises preemption and its holder could only spin while the probe parks.
- **M7 enters the continuation at `aarch64_user_work`**, the function `boot.S` calls after `handle_irq`,
  with interrupts masked and an EL0 frame, rather than through an interrupt taken in user mode, because the
  probe runs at EL1; the signal is published by the kill path (`signal_process_from_kernel`).
- **M8 runs the nofault copy with interrupts masked**, as its callers do, so the decision under test is
  `memory::fault::busy_refaults`; the copy's per-CPU flag is not meant to hold across a preemption.
- **One boot-test run selects these cases.** A kernel built with `BREENIX_BOOT_TESTS_ONLY` runs only the
  named registry tests, and `scripts/run-arm64-boot-test.sh` takes `BREENIX_ARM64_BOOT_TEST_SMP` and
  `BREENIX_ARM64_BOOT_TEST_TIMEOUT`, because its default boot has one CPU and a one-CPU ARM64 boot wedges
  before the registry's tests start (#617); unset, both behave as before.
- **A `BOOT_TESTS=1` run of that script exits 0 only on the kernel's `[BOOT_TESTS:PASS]`,** whatever its
  mode, and its wait covers the verdict, because `quick` exited 0 on the boot greeting beside a
  `[BOOT_TESTS:FAIL...]` line (`tests/arm64_boot_test_verdict_test.py`). The selection gate in
  `run_all_tests` is checked from its own text by `tests/boot_test_selection_gate_test.py`, since
  `tests/boot_test_selection.rs` reaches only the name matching.
- **The M7 and M8 probes run in the serial stage and wait for their receipt** (`TestStage::SerialBoot`;
  `finish_probe` returns once `boot_reclaim_locations` finds the probe's pid in neither reclaim queue),
  because each probe's process takes frames and queues a receipt, which the parallel cohort's
  `fork_exit_defer_reclaim_pairing_test` would count in its exact frame and retired-root accounting.
- **They are registered in the process subsystem, after its five serial gates**, rather than with the
  sync-return tests in the interrupt subsystem, because `teardown_structure`'s broken-variant ratchet
  mutates the registry's first `TestStage::SerialBoot` entry, which must stay the frame-custody gate.
- **E2.8's checks follow the moved names.** `fault_lock_order_structure.rs` checks the handlers reach the
  mapping lock through `memory::fault::resolve` and that only `resolve_fault` sleeps;
  `context_restore_structure.rs`'s timer, dispatch and terminated-delivery checks read the continuation.

### E2.10a-f: preemptible syscalls by class

- **Scope.** §4.4-§4.5, one PR per class. 10a carries this group's Tier-1 commit: the class table, the
  baseline-setting entry change and the removal of the syscall-return TSS writes (§4.5).
- **Tests:**
  - a structure test that `set_tss_rsp0` and `update_tss_rsp0` are reached only from dispatch, AP
    start-up and boot, or after the exit `cli`, and not from `rust_syscall_handler`. It is red on today's
    tree at `handler.rs:313` and `:618`;
  - a structure test that the table lists exactly the converted set;
  - a structure test that the converted classes' modules have no raw spin locks or unpinned per-CPU reads
    left on their allowlists;
  - a host model of entry and exit for both classes: baseline 1 with the brake, baseline 0 without, and
    custody unchanged. It includes entry on a kill-claimed thread for each class: the custody park
    leaves the depth at the class's baseline and does not underflow. It is red on today's
    `enter_syscall` for the preemptible class;
  - a structure test that every `SyscallNumber` dispatch arm on x86 and ARM64 has a class, and that
    getrandom is not in class a; <!-- claim-lint:ok: normative requirement of docs/plans/e2-sleepable-contexts.md under ruling DEV-37(2), not a measured result. -->
  - a kernel test in the testing feature, driven by a fixed point: it sets `need_resched` at a named spot
    inside a converted syscall and checks that the thread is preempted and resumes with its result intact.
- **Risk retired.** Long syscalls that hold a CPU against runnable work. Latency to get running again then
  depends on the scheduler, not on syscall length.
- **Rows.**
  - `process.getpid` (4.19x) in 10a: each syscall drops a level take-and-release and the softirq check
    behind it. The prediction is small, because entry and exit carry other work.
  - `process.fork-exec` in 10e.
  - `network.tcp-*` and `memory.malloc-4t` from contended threads in 10c and 10d.
  - The compile rows are where the effect should show (cargo with four jobs). Since #3250 the QEMU rig
    runs them on Breenix with the hosted fork (`userland/bbench/RIG.md:130-137`), so they are read on
    the rig, and on the R240 after the batched flash.
- **Boot.** One ARM64 QEMU boot per class, of the cases that class reaches: preemption in the middle of a
  syscall is a timing effect. x86 gets its evidence at the flash.
- **E2.10a's deviations (DEV-39(2)).** Nine details the code decided. 0 of the 9 changes a data
  structure, an interface, a lock order or a phase boundary.
  - *The entry's level is a pin.* Entry still takes its one level for both classes; custody releases it
    for a preemptible class once the thread's baseline is recorded (`park_core::enter_syscall`), and the
    return path takes it back for both classes (`park_core::return_braked`). Reason: the shared entry and
    return code's per-CPU reads (§4.5's audit of `handler.rs` and `syscall_entry.rs`, including
    `irq_log::flush_local_try`) then stay pinned, and only the handler runs at depth 0.
  - *The custody wait's waker.* The withdrawal's wake is issued by `scheduler::claim_process_threads_for_kill`
    after it releases the claims, outside the scheduler lock, not inside `release_kill_claim`. Reason: a
    waiter publishes under the custody queue's lock and then takes the scheduler's, so a wake under the
    scheduler lock would invert that order on ARM64.
  - *The nofault flag stays per CPU in 10a.* Reason: its only setter, `write_user_bytes_nofault`, runs
    with interrupts masked, so no thread is preempted while it is set, and class a's copies do not use it.
    The class that converts the signal-frame writers moves it to the thread.
  - *No `CpuPin` guard type in 10a.* Reason: class a's per-CPU reads are all inside interrupt-masked
    sections (`arch_without_interrupts`, the scheduler lock), which pin more strongly, and
    `task::thread::CpuPin` already names a thread's placement; a class that needs the guard gives it
    another name. <!-- claim-lint:ok: tests/syscall_class_structure.rs checks it, in per_cpu_reads_stay_on_the_shrinking_allowlist and converted_arm64_wrappers_have_no_unpinned_per_cpu_read. -->
  - *PROCESS_MANAGER in class a.* getppid and getpid's fallback take it, and it is a raw spin lock until
    E2.6b reaches `process/`. Reason: its guard masks interrupts on ARM64 and raises the depth on x86, so
    its holder cannot be preempted, which is what condition 1 protects.
  - *Class a's handlers move.* getpid, gettid, getppid and uname move from `syscall/handlers.rs`, which is
    on the raw-lock allowlist, to `syscall/leaf.rs`. Reason: the allowlist test checks converted modules
    by file.
  - *Groups b-f.* Arms the design does not name are in f. Reason: the table must class each arm now;
    each later PR reads its group's handlers before it converts it.
  - *The kernel test.* It is a `boot_tests` registry test, as E2.3's and E2.9's fixed-point tests are, and
    it runs getpid through `handle_el0_syscall` from a process's thread in kernel mode
    (`arch_impl/aarch64/user_space_probe.rs`) rather than from an `svc` at EL0. Reason: the serial
    boot-test stage runs before user space, and the full handler's first-syscall marker would report EL0
    falsely.
  - *RSP0.* The code reading found no path where only the syscall return sets RSP0: each write of the
    per-CPU kernel stack top writes TSS.RSP0 with it (`per_cpu::update_tss_rsp0`; boot and AP start-up
    set both), so the two removed writes stored the value RSP0 already held.

### E2.11: retire the brake

- **Scope.** Delete the `Braked` class, the entry increment, `park_baseline` and
  `baseline_irqs_masked`. This is a Tier-1 commit of its own. In a separate commit, delete
  `park::Braked`, and have the ARM64 `test-loader` create its test processes unqueued and enqueue them
  once its reads end (§6).
- **Tests.** The structure test now requires the class table to be empty and gone. The baseline model
  reduces to depth 0 at entry.
- **Risk retired.** The last caller-dependent rule (R4 closed).
- **Rows.** As 10a. **Boot.** One ARM64 QEMU boot, plus the coordinator's flash.

## 9. Test catalogue

| Check | Where | First red in |
|---|---|---|
| Event-queue interleaving model over the queue trait (old and new queue), out-of-memory, IRQ try-lock and owed wake, deferred wake, wait ends | `#[cfg(test)]` module beside the new queue, as the existing queue tests are | E2.1 |
| `park::context` table and baseline model | `kernel/src/task/park` `#[cfg(test)]` | E2.2 |
| No private sleep predicates | `tests/park_contract_structure.rs` | E2.2 |
| Parking and parked, through the interrupt-exit decision seam; fixed-point interrupt-exit kernel test | `kernel/src/task` `#[cfg(test)]`; testing-feature kernel test | E2.3 |
| No halting as current outside idle and early boot | `tests/park_contract_structure.rs` | E2.3 |
| The DEV-24 context and the boot handoff through the admission seam; early-boot token and readiness | `kernel/src/drivers/ahci` `#[cfg(test)]`; `tools/breenfs-host-tests`; `tools/vfs-host-tests` | E2.4 |
| I7 mount-lock guard; reader, commit and writer interleavings | `tools/breenfs-host-tests` | E2.5 |
| Lock validator; raw-spin-lock ban; x86 ISR lock inventory | `kernel/src/sync` `#[cfg(test)]`; `tests/sync_lock_types_structure.rs` | E2.6, E2.7 |
| Syscall entry order | `tests/syscall_entry_order_structure.rs` | E2.7 |
| Address-space lifetime and fork copy; fault paths off PROCESS_MANAGER | host models; `tests/fault_lock_order_structure.rs`; `tools/pagetable-host-tests` | E2.8 |
| Restartable-fault interleavings through `resolve_fault`; ARM64 exception-return and signal-continuation kernel tests | `tools/pagetable-host-tests`; testing-feature kernel tests | E2.9 |
| Class table, `CpuPin` allowlist, fixed-point preemption kernel test | `tests/syscall_class_structure.rs`; testing-feature kernel test | E2.10 |

The structure tests B1 names (`tests/pipe_fifo_blocking_structure.rs`, `tests/teardown_structure.rs`,
`tests/durable_irq_wakes_test.py`, `tests/wait_epoch.rs`, `tests/timer_wake_dispatch_structure.rs`), along
with `tests/preempt_bracket_structure.rs`, `tests/breenfs_mount_lock_test.py` and
`tests/fork_lock_order_structure.rs`, are kept, or are updated only where they pin a name that changes.
E2 weakens no check in them.

## 10. bbench rows (DEV-31)

The baseline is the ARM64 QEMU series `qemu-20261127-731f1d00` (Breenix and Linux, same VM shape, 5 samples
per row). Ratio above 1 means slower than Linux (DEV-28(1)). That series predates #3250, which gave
the rig guests 2048 MiB, a BreenFS root on Breenix and an ext4 root on Linux, and Breenix compile rows
(`userland/bbench/RIG.md:20-25`, `:130-146`). So the figures below give the size of each gap, not the
comparison point. Each PR's before-series is recorded on the rig as it is when that PR lands.

| Row | Breenix | Linux | Ratio | E2 PRs that may move it |
|---|---|---|---|---|
| `process.fork-exec` (ms per child) | 2.526 | 0.218 | 11.58 | E2.3, E2.8, E2.10e |
| `process.getpid` (ms per 1M) | 455.4 | 108.8 | 4.19 | E2.10a, E2.11 (small) |
| `memory.anonymous-touch` (s) | 0.0795 | 0.0309 | 2.57 | E2.8, E2.9 |
| `memory.driver-touch` (s) | 0.00517 | 0.00134 | 3.87 | E2.8, E2.9 |
| `memory.malloc-4t` (ms) | 4662 | 7.74 | 602 | E2.8, E2.10d (in part; Phase 1.3 and E7 own the rest) |
| `network.tcp-guest-to-host` (MB/s) | 58.0 | 362.7 | 6.25 | E2.10c (contention only) |
| `network.tcp-host-to-guest` (MB/s) | 76.6 | 828.8 | 10.81 | E2.10c (contention only) |
| `memory.driver-mmap` (s) | 0.171 | 0.0000011 | 157,671 | No E2 PR. E3 (lazy mmap) on top of E2.9 |

Notes on the table:

- **Predictions, not results.** Each prediction comes from reading the code. The before-and-after series
  decides. A PR that predicts a move and does not show it says so in its body. That does not fail the PR, but it
  re-opens the attribution.
- **Neutral rows.** E2.1, E2.2, E2.6 and E2.7 are expected to be neutral on QEMU. Their series check that
  they are, chiefly on `ssh.round-trip` (0.53x) and `memory.copy-bytes` (1.03x).
- **Disk rows.** Since #3250 the rig's disk rows run on Breenix's BreenFS root over virtio-blk
  (`userland/bbench/RIG.md:139-146`). They can show E2.5 (BreenFS lock order) and E2.4's virtio-blk
  waits, but not AHCI, which only the R240 has. E2.4's AHCI part is read on the R240 after a batched
  kernel-only flash (DEV-31(2)), within DEV-23's limits.
- **Compile rows.** Since #3250 they run on Breenix with the hosted fork (`RIG.md:130-137`). They are where
  E2.10's preemption and E2.8's fault scaling should matter most (cargo with four jobs). They are read on
  the rig and on the R240.

## 11. Interfaces with other work

- **E1 (kernel memory).** A heap or frame allocation that fails returns an error. A sleepable caller may
  then park for reclaim (§5.2's memory wait target). E1 defines the wake source. E2 defines who may wait.
- **E3 (page cache).** Builds lazy mmap, readahead and fault-around on E2.9's fault protocol and its
  filling-page wait. E3 also makes exec text shared (R6), which needs faults that can sleep.
- **E4 (queued block layer).** Replaces slot-0 queueing and `PORT_IO_OWNER`. It inherits E2.4's caller
  rule and early-boot token unchanged.
- **E5 (BreenFS concurrency).** Starts from E2.5 and keeps I7 (§7.4).
- **E8 (process and VM ownership).** Starts from E2.8's `AddressSpace`, its mapping lock and the thread's
  direct reference (§5.1).
- **E9 (scheduler) and brief B3.** E9 owns the preemption-count layout and softirqs. E2 reaches them only
  through `preempt::depth()`, the guard types and `park::context()`. E9's shootdowns as ordinary IPIs
  depend on E2.7, so that CPUs no longer spin in syscalls with IF clear.
- **E6 (userspace ABI, `docs/plans/e6-userspace-abi.md`).** E6 changes what a signal frame holds: an
  XSAVE standard image, plus validation on sigreturn. E2 changes where and in what context the frame is
  written: E2.8 moves the write outside PROCESS_MANAGER, and E2.9 moves it onto the return-to-user
  continuation, where it may sleep (§5.1). The two efforts touch the same delivery code. Whichever lands
  second merges the other's change and keeps both properties. A larger XSAVE frame is also more likely to
  fault on the user stack, which E2.9 lets sleep and restart.
- **R17 (#3238, merged).** The durable interrupt wake transport E2.1 calls.

## 12. Decisions for the coordinator

- **Q1. Boot evidence for the Tier-1 changes on x86** (E2.7, E2.10a, E2.11). CLAUDE.md requires boot
  evidence for a Tier-1 edit. x86 QEMU is not used (DEV-31(2)), and this lane has no R240 access. The proposal is that
  each of these PRs merges on its host tests and review, and its boot evidence is the coordinator's next
  kernel-only flash (staging boot and SSH). The alternative is to hold the merge until a flash of the PR
  head. The coordinator decides which.
- **Q2. A BreenFS volume in the QEMU rig.** Settled by #3250: the rig's Breenix guest now runs on a
  BreenFS root, so E2.5, E5 and E11 can be judged on the primary rig (DEV-31(1)). No decision is needed.
- **Q3. Which lane carries E2.5.** If E5's lane opens first, the coordinator assigns E2.5 to one of the
  two lanes.
- **Q4. ext2's lock across I/O.** It stays out of scope (§7.4) unless the coordinator adds it. Since
  #3250 it no longer bears on the QEMU disk rows, which run on BreenFS.

## 13. References

- Intel 64 and IA-32 Architectures Software Developer's Manual, Vol. 3A:
  - "Interrupt and Exception Handling": exception classes (fault versus trap), interrupt-gate IF clearing,
    and Interrupt 14 (#PF), its error code and CR2;
  - the memory-ordering section of "Multiple-Processor Management".
- Arm Architecture Reference Manual for A-profile (DDI 0487):
  - B2, "The AArch64 Application Level Memory Model";
  - the AArch64 exception model: exception entry, ELR_EL1, ESR_EL1, FAR_EL1 and PSTATE.DAIF masking on
    entry.
- Serial ATA AHCI 1.3.1: port registers PxCI, PxIS and PxIE, and command completion.
- POSIX.1-2017 XSH §2.4, "Signal Concepts", and the EINTR and timeout rules of read, write, poll, select,
  sem_timedwait and mq_timedreceive.
- B. W. Lampson and D. D. Redell, "Experience with Processes and Monitors in Mesa", CACM 23(2), 1980.
- A. D. Birrell, "An Introduction to Programming with Threads", DEC SRC Report 35, 1989.
- C. A. R. Hoare, "Monitors: An Operating System Structuring Concept", CACM 17(10), 1974.
- J. W. Havender, "Avoiding Deadlock in Multitasking Systems", IBM Systems Journal 7(2), 1968.
- H. T. Kung and J. T. Robinson, "On Optimistic Methods for Concurrency Control", ACM TODS 6(2), 1981.
- O. Rodeh, "B-trees, Shadowing, and Clones", ACM TOS 3(4), 2008.
- A. T. Clements, M. F. Kaashoek and N. Zeldovich, "RadixVM: Scalable Address Spaces for Multithreaded
  Applications", EuroSys 2013 (address-space locking that scales with threads).
- R. H. Arpaci-Dusseau and A. C. Arpaci-Dusseau, *Operating Systems: Three Easy Pieces*: "Locks",
  "Condition Variables", "Common Concurrency Problems" and "I/O Devices".
