# Polling Allowlist

This document formalizes the **polling-elimination gate** for cases where a bounded spin is the architecturally-correct primitive (hardware settle, register handshake) rather than event polling that should be converted to IRQ-driven completion.

**Policy:** Allowlisted spins MUST:
1. Be bounded by a maximum iteration count (no infinite spin)
2. Be on a hardware-handshake or hardware-settle code path (not event polling)
3. Be documented inline with a comment referencing this allowlist

**Allowlisted sites:**

## P15: PCI PM D3hot→D0 settle delay

- **File:** `kernel/src/drivers/pci.rs` (in `Device::set_power_state_d0()`)
- **Loop:** `for _ in 0..10_000_000u64 { core::hint::spin_loop(); }`
- **Justification:** PCI spec PM 3.0 §5.4.2 requires a 10ms delay after the D3hot→D0 power-state transition before any device access. This is a hardware-settle delay (the device's internal state machine needs time to re-power), not event polling.
- **Bounded:** 10M iterations on aarch64 = ~10ms at 1 GHz. Safe upper bound.
- **Frequency:** Once per PCI device that needs PM transition (boot only).
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion.

## P11: VirtIO reset status handshake

- **File:** `kernel/src/drivers/virtio/mod.rs` (in `VirtioDevice::init()`)
- **Loop:** Reads the device status until it is 0, at most `RESET_POLLS` (1,000,000) times. A device that does not get there is not used.
- **Justification:** VirtIO spec §3.1.1 ("Driver Initialization") requires the driver to reset the device and wait for the device to indicate completion by setting `Device Status` to 0. This is a hardware handshake (the device's internal state machine takes a bounded time to clear), not event polling.
- **Bounded:** By the count of reads. Each is a port access of about a microsecond, so the bound is on the order of a second.
- **Frequency:** Once per VirtIO device at driver init (boot only).
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion.

## P18: Completion::wait_timeout() early-boot polling fallback

- **File:** `kernel/src/task/completion.rs` (`Completion::poll_early_boot()`)
- **Loop:** Reads `done` until it holds the expected token or the limit is reached.
- **Justification:** Used only in early boot, by the thread that holds the early-boot I/O token (`task::park::io_context()` returns `EarlyBoot`). The scheduler does not dispatch yet, so that thread cannot park. A context that may park sleeps instead, and any other context is refused.
- **Bounded:** By the caller's `timeout_ns`: a CNTPCT deadline on ARM64, and one iteration for each microsecond of it on x86.
- **Frequency:** Limited to early boot, before the scheduler dispatches.
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion. Architecturally necessary fallback for pre-scheduler boot.

## P16: GICv3 redistributor wake handshake

- **File:** `kernel/src/arch_impl/aarch64/gic.rs` (in `init_gicv3_redistributor()`)
- **Loop:** Reads `GICR_WAKER` until `ChildrenAsleep` is 0, at most `GICR_WAKE_READS` (100,000) times.
- **Justification:** Arm IHI 0069, "GICR_WAKER, Redistributor Wake Register": after software clears `ProcessorSleep`, the redistributor forwards no interrupt to the CPU until `ChildrenAsleep` reads as 0. It is a register handshake, and it cannot be interrupt-driven, because it is what makes interrupts arrive.
- **Precedent:** The architecture specifies this poll and gives no other notification.
- **Bounded:** By the count of reads. When it is reached, a secondary CPU logs it and stays offline, and the boot CPU panics, because no interrupt could reach it.
- **Frequency:** Once per CPU as it comes up (boot only).
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion.

## P21: GICv3 distributor control handshake

- **File:** `kernel/src/arch_impl/aarch64/gic.rs` (in `gicd_write_ctlr()`)
- **Loop:** Reads `GICD_CTLR` until `RWP` is 0, at most `GICD_CTLR_READS` (100,000) times.
- **Justification:** Arm IHI 0069, "GICD_CTLR, Distributor Control Register": a write that turns an interrupt group off takes effect when `RWP` reads as 0, and affinity routing may be turned on only then. It is a register handshake, and it cannot be interrupt-driven, because it is what makes interrupts arrive.
- **Bounded:** By the count of reads. When it is reached, the boot CPU logs it and panics, because nothing may be routed while the write is pending.
- **Frequency:** Three times, on the boot CPU, as the controller is set up (boot only).
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion.

## P17: SMP secondary CPU online wait

- **File:** `kernel/src/main_aarch64.rs` (boot-time SMP bring-up wait after PSCI CPU_ON)
- **Loop:** A bounded `loop { ... core::hint::spin_loop(); }` exits immediately once `cpus_online() >= expected` and otherwise observes both the online count and the sum of monotonic per-CPU bring-up stages. The stage sum is sampled every 4,096 iterations while the online count is unchanged; each per-CPU stage occupies its own 64-byte cache line, so diagnostics neither scan all stages on every spin nor make concurrent secondary publishers falsely share a line. An advance of either signal re-arms the no-progress window, and the no-progress verdict always takes a fresh stage sample before failing. Once per second, each still-offline CPU gets a stage-number/name breadcrumb; final diagnostics add its last PSCI status and whether its stage advanced during this wait.
- **Justification:** Boot CPU waits for secondary CPUs to come online after issuing PSCI CPU_ON requests. The secondary CPUs increment `cpus_online` once they reach their entry point. Bounded CPU-management handshake (NOT event polling) — there is no IRQ available for "CPU now online" because the GIC distributor isn't fully wired across CPUs until each is up.
- **Bounded:** In `boot_tests` builds (#522 C5 fix pass, 2026-09-07: halved from 20s/40s -- see `planning/green-program/tracing/522-C5-2026-09-07.md`), ten seconds of CNTVCT time without an online-count or bring-up-stage advance ends the wait; real secondary progress re-arms that window, and a separate fifteen-second absolute ceiling runs from the wait's own `start`. A SEPARATE initialization watchdog (`kernel::test_framework::INITIALIZATION_WATCHDOG_BUDGET_MILLISECONDS`, 20,000ms published floor), anchored near kernel entry before initialization, SMP release, or boot tests, also bounds this wait -- but its real per-boot ceiling is computed dynamically as `max(published_floor, local_ceiling + measured_gap + margin)`, where `measured_gap` is the actual elapsed CNTVCT time between the watchdog's kernel-entry anchor and this wait's own `start`. That construction guarantees the watchdog's deadline is never earlier than this wait's own 15-second local-ceiling deadline, so the watchdog cannot narrow this wait's promised local window; it only bounds a pathologically slow initialization phase that never even reaches this wait. P20's exit-kick gate no longer shares this clock at all -- it spends a separately anchored, separately sized test-phase budget; see P20 below. Starvation testing measured roughly eight seconds for the longest individual wait and at most ten seconds total from wait entry -- 1.5x and 1.875x headroom under the new 15-second ceiling, versus 4x/5x under the pre-fix-pass 40-second one. Plain kernels use a two-second no-progress window and four-second absolute ceiling, unchanged by this round. An unconditional delta check every 10,000,000 loop iterations ends the wait with a distinct `[smp] CNTVCT stalled` diagnostic if the counter made no advance between samples, so a fully frozen time source cannot make the spin unbounded. Deadline deltas use a shared forward-only helper; a backwards CNTVCT read contributes zero elapsed time rather than becoming a huge unsigned timeout. A zero `CNTFRQ_EL0` reading uses the lowest plausible 1MHz fallback and therefore errs toward shorter deadlines. A missing watchdog anchor ends the boot-test wait immediately. The loop exits as soon as all expected CPUs are online. claim-lint:ok: #522 C5 fix pass; the dynamic ceiling formula and the reduced constants are pinned in `tests/teardown_structure.rs::fix_pass_v1_watchdog_not_tighter_than_local_ceiling` and `fix_pass_v3_watchdog_and_test_phase_budgets_fit_under_hard_timeout`.
- **Frequency:** Once at boot, after PSCI CPU_ON broadcast.
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion.

## P19: PSCI CPU_ON transient-failure retry backoff

- **File:** `kernel/src/arch_impl/aarch64/smp.rs` (`release_cpu()` and `psci_cpu_on_retry_backoff()`)
- **Loop:** At most four CPU_ON attempts. Each attempt preserves the existing HVC64 → HVC32 conduit order; the attempt is retryable when either conduit returns transient `DENIED` or `INTERNAL_FAILURE`, even if the other conduit returns a permanent status such as `NOT_SUPPORTED`. Permanent failures from both conduits end the probe immediately. The 500µs inter-attempt backoff is bounded by both CNTVCT and a 1,000,000-iteration safety cap.
- **Justification:** A transient firmware/hypervisor failure should not permanently reduce the expected CPU count. `SUCCESS` and `ON_PENDING` are accepted; `ON_PENDING` is left to P17's separately bounded online wait. `ALREADY_ON` is returned distinctly and is not counted as a new launch because only Breenix's per-CPU online publication proves that the expected secondary entry path is progressing. Permanent topology/probe errors are returned without retry, and SMC remains excluded.
- **Bounded:** At most four attempts and three 500µs backoffs per CPU. A zero `CNTFRQ_EL0` reading uses the same conservative 1MHz fallback as P17. The last raw status is retained per CPU for P17 timeout diagnostics.
- **Frequency:** Once per probed secondary CPU during boot.
- **Status:** ALLOWLISTED — bounded CPU-management retry.

## P20: Exit-kick boot-test cross-CPU waits

- **File:** `kernel/src/tracing/providers/teardown.rs` (`spin_with_resched()`, `join_with_resched()`, and their existing coordinator-owned call sites)
- **Loop:** The boot-test coordinator polls reservation, completion, worker-ready, and kthread-exit conditions. No wait was moved into a publisher or observer closure.
- **Progress bound:** Each wait has an unconditional eight-second floor from its own entry plus a three-second no-further-progress deadline from the most recent observed advance. The effective no-progress deadline is `min(max(wait_start + 8s, last_advance + 3s), gate_start + 45s, test_phase_liveness_start + 60s)` (the third term was `phase_liveness_start + 65s` before #522 C5 separated the test-phase budget from the initialization watchdog), so one early advance in a multi-worker union cannot shorten an unseen sibling's first-schedule allowance and no recovery can extend either aggregate clock. Only genuine worker-owned work/publish transitions or lock-free per-TID exit-stage counters contribute; CPU timer ticks and polling iterations do not. The `workers_ready == 3` wait records all three worker counters individually and uses their saturating union. The observer counter advances only when it starts running, claims a real publication, observes the monotonic publisher-completion state change, or publishes its own completion. Publisher A's join uses the union of publisher A and its observer dependency while A can be blocked on that observer; the 15-second per-wait ceiling still independently proves that A joins. Other storm joins use the awaited worker's own counter. The exit-stage terminal increment occurs after the kthread's `exited` store; the first exit-stage increment occurs before affinity is cleared. claim-lint:ok: #522 C5; the ceiling order is pinned in `tests/teardown_structure.rs::test_phase_budget_is_anchored_at_test_phase_entry` and read back in 3 of 3 strict boots in `planning/green-program/tracing/522-C5-2026-09-07.md`.
- **Hard bounds and recovery:** Every wait has a distinct 15-second absolute ceiling, and the entire gate invocation has a separate 45-second ceiling measured once before gate work begins. The gate also consumes a 60-second test-phase liveness budget (`kernel::test_framework::TEST_PHASE_LIVENESS_BUDGET_MILLISECONDS`), whose anchor is published once at test-phase entry (`run_all_tests`, NOT kernel entry -- #522 C5 separated this from P17's own initialization watchdog, which the gate no longer reads) and is never re-armed. The same test-phase budget is also spent, sequentially after this gate, by two other boot-test fixtures (`exit_kick_worker_window_isolation_test`, `exit_kick_budget_anchor_isolation_test`); a healthy boot's combined consumption of the 60s budget across all three is about 52s. Each wait checks all three bounds, kicks every CPU in its dependency set, and resends the reschedule SGI about every 50ms. Gate entry, wait entry, and every re-kick also advance a boot-test-only relaxed-atomic heartbeat consumed by CPU 0's soft-lockup detector. That prevents the generic five-second detector from preempting the gate's worker-specific eight-second verdict without counting timer ticks as worker progress or changing production watchdog behavior. Every 100,000 coordinator iterations, an unconditional delta check fails if CNTVCT made zero progress. Deadline deltas use the shared forward-only helper, so a backwards read contributes zero elapsed time rather than triggering an immediate ceiling. If `CNTFRQ_EL0` is zero, or if the shared anchor is unavailable, the gate fails immediately instead of guessing or starting a fresh budget. The condition is re-read at a verdict; only a no-progress verdict that raced a late-true condition returns success. Per-wait, gate, Phase-1, and counter failures remain failures. claim-lint:ok: #522 C5; the classification order (PhaseOneCeiling, then GateCeiling, then AbsoluteCeiling, then NoProgress, then CounterStall) is pinned in `tests/teardown_structure.rs`.
- **Diagnostics:** At a verdict, one line records wait/cause, elapsed time, effective deadline budget, re-kick count, online CPUs, current condition, aggregate progress start/final values, the three individual worker-progress start/final values, and time since last progress. For a no-progress verdict, `window_budget_ms` is the effective deadline measured from wait entry (at least eight seconds and possibly later after progress); it is 15 seconds for per-wait ceiling expiry, 45 seconds for aggregate gate expiry, 60 seconds measured from the test-phase entry anchor for the test-phase (Phase-1) ceiling expiry, and zero for counter/join failures. Per-site no-progress and absolute-wait failures retain the CPU-specific `exit_kick_gate: ... unresponsive` permanent message. Gate-ceiling, test-phase Phase-1-ceiling, counter-frequency, CNTVCT-stall, exit-progress, and final-join failures use cause-specific non-`unresponsive` permanent messages and therefore cannot be misclassified by the canonical grep. Every wait lasting at least three seconds emits at most one breadcrumb per second. claim-lint:ok: #522 C5; the cause-to-budget mapping is pinned in tests/teardown_structure.rs and read back over 3 of 3 strict boots in planning/green-program/tracing/522-C5-2026-09-07.md.
- **Aggregate boundedness:** P17 and P20 no longer share one clock (#522 C5, 2026-09-07): P17's initialization watchdog (20,000ms published floor, dynamically extended -- see P17 above) and P20's test-phase budget (60,000ms, anchored at test-phase entry) are sequential and separately anchored. Their published-constant worst-case sum is 20,000 + 60,000 = 80,000ms, ten seconds inside the strict harness's 90,000ms `timeout` (`docker/qemu/run-aarch64-boot-test-strict.sh`). A gate whose condition remains false at its own 45-second local ceiling emits `cause=gate_ceiling` and a permanent gate-budget message that explicitly disclaims a per-CPU stall. One that exhausts the test-phase remainder emits `cause=phase_one_ceiling` and the analogous test-phase-budget message (renamed from `phase_one_liveness` at #522 C5; the `cause=` string itself, `phase_one_ceiling`, is unchanged). Neither matches `exit_kick_gate:.*unresponsive` or names an innocent worker CPU. Full derivation and evidence: `planning/green-program/tracing/522-C5-2026-09-07.md`.
- **Status:** ALLOWLISTED — boot-test-only bounded cross-CPU handshake.

## P12: AHCI register handshakes (Sites 3, 4, and 5)

- **File:** `kernel/src/drivers/ahci/mod.rs`
- **Site 3, engine and controller state:** `stop_cmd()` waits for `PORT_CMD.CR`, then for `PORT_CMD.FR`, to clear, 500 ms each. `start_cmd()` waits for `CR` to clear, at most 1,000,000 reads. `recover_stopped_port()` waits 500 ms for the port to stop, holds a COMRESET for one millisecond, and waits `AHCI_TIMEOUT_SECS` for the link. On x86, `init()` waits `AHCI_TIMEOUT_SECS` for the firmware to hand over the controller and one second for the HBA reset.
- **Site 4, device readiness:** `wait_ready()` waits for the taskfile's `BSY` and `DRQ` to clear, up to `AHCI_TIMEOUT_SECS`.
- **Site 5, platform interrupt probe (ARM64):** `probe_platform_irq()` waits up to two seconds for its own IDENTIFY to clear `PORT_CI`. It leaves `PORT_IS` set, to see which interrupt line the controller raises.
- **Loop:** Reads a register with `core::hint::spin_loop()` between reads, or `wfe` in Site 5, until its bits have the wanted value or the limit is reached. Most of these use `wait_for_recovery()`.
- **Justification:** These are register handshakes that AHCI 1.3.1 requires (10.1.2, 10.3.2, 10.4.2, and 10.6), not polling for a command that an interrupt completes. No interrupt reports that an engine stopped, that a reset ended, or that a device is ready, and Site 5 runs to find out which interrupt there is.
- **Bounded:** By counter time, as above, except the count of reads in `start_cmd()`.
- **Frequency:** Controller initialization, the platform interrupt probe, and the recovery of a port after a failed command or a link change. Site 4 also runs before each command is issued.
- **Status:** ALLOWLISTED — not subject to polling-elimination conversion.

## P12-Site-2: AHCI command completion in early boot

- **File:** `kernel/src/drivers/ahci/mod.rs`, the `EarlyBootPoll` branch of `wait_cmd_slot0_inner()`.
- **Loop:** Poll `PORT_CI` and `PORT_IS` until slot 0 clears, an error shows, the interrupt handler retires the command, or the counter deadline passes.
- **Justification:** A command from a thread that may park sleeps on its completion, which the interrupt or, where completions raise none, this CPU's completion poller (P12-Site-9) signals. Only the boot thread, holding the early-boot I/O token before the scheduler dispatches, polls. A command from any other context, or on a CPU without a completion source, is refused.
- **Bounded:** `AHCI_TIMEOUT_SECS` using CNTPCT on ARM64 and calibrated TSC on x86.
- **Frequency:** Commands issued in early boot.
- **Status:** ALLOWLISTED.

## P12-Site-7: AHCI interrupt handler's looks at a port

- **File:** `kernel/src/drivers/ahci/mod.rs`, `handle_interrupt()`.
- **Loop:** For each port with something to report, read `PORT_CI`, `PORT_IS`, and the taskfile, retire the command if it has ended, acknowledge what was read, and look again until a look finds nothing.
- **Justification:** This is interrupt-context stabilization, not a wait for a future external event. An acknowledged event can be followed by another before the handler returns, and an event after the last look raises an interrupt of its own.
- **Bounded:** `ISR_LOOKS` caps it at 8 looks per port.
- **Frequency:** Runtime AHCI interrupt handling.
- **Status:** ALLOWLISTED — interrupt-context site; not subject to polling-elimination conversion.

## P12-Site-9: AHCI completion pollers where completions raise no interrupt (ARM64)

- **File:** `kernel/src/drivers/ahci/mod.rs`, `completion_poller()` and `poll_ports()`.
- **Loop:** While a slot-0 command is armed on any port, read that port's `PORT_IS` and `PORT_CI` and complete the command as the interrupt handler does; with no command armed, block until a waiter hands one over.
- **Justification:** VMware's ARM64 platform has no GICv2m, and this kernel routes no INTx there, so the controller's completions raise no interrupt it can take. The waiter parks in the command's uninterruptible completion wait, as it would for the interrupt, and hands the command to its own CPU's poller, which that CPU runs next. Without it the waiter busy-polled `PORT_CI` in its own system call for the whole command, so it did not park (#2139).
- **Precedent:** the AHCI 1.3.1 specification: `PxIS` records a port's completion and error status whether or not `PxIE` enables the interrupt for it, so software without the interrupt learns of completion by reading `PxIS` and `PxCI`. The clean-room rule of P12-Site-8 applies, so no donor driver is cited.
- **Bounded:** each armed command is disarmed when its waiter's 5 s timeout passes, and a poller blocks once no command is armed.
- **Frequency:** Runtime AHCI commands on a controller without a completion interrupt.
- **Status:** ALLOWLISTED.

## P12-Site-8: AHCI link establishment after the HBA reset (x86)

- **File:** `kernel/src/drivers/ahci/mod.rs`, `spin_up_ports()`.
- **Loop:** Poll each implemented port's `PxSSTS.DET` until each reads 3 (Phy communication established) or one second of TSC time passes; after a COMRESET of the ports still without a link (`PxSCTL.DET` held at 1 for two milliseconds of TSC time, then 0), poll again for up to one second.
- **Justification:** The HBA reset makes each implemented port renegotiate its link, a controller that reports `CAP.SSS` also leaves each device unspun until software sets `PxCMD.SUD`, and a device is usable only once `PxSSTS.DET` reads 3; COMRESET needs `PxSCTL.DET` held at 1 for at least a millisecond (AHCI 1.3.1, 10.10.1, 10.4.2, 3.3.10 and 3.3.11). These are link-establishment handshakes during controller initialization, before a port has a command list or any interrupt source, not polling for a future completion.
- **Precedent:** the AHCI 1.3.1 specification. The x86-metal clean-room rule (`docs/metal/README.md`, "Clean-room rule") applies to this driver, so no donor driver is cited for it.
- **Bounded:** two seconds and two milliseconds of calibrated TSC time per controller at most; a port with no device costs the whole of both waits.
- **Frequency:** Once per controller initialization.
- **Status:** ALLOWLISTED.
