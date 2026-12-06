# Breenix OS Project Roadmap

The server effort's clean reboot and power-off milestone is tracked in
[PR #2321](https://github.com/ryanbreen/breenix/pull/2321), following
[the server plan](../metal/server-plan.md). The PR records hardware acceptance and landing status.
The panic reset fault currently exercises early boot, before SMP and storage start.

This is the master project roadmap for Breenix OS: current development status,
completed phases, in-progress work, and planned work. Update after each PR
merge and when starting new work.

Detailed, per-issue tracking lives in GitHub Issues (`gh issue list` /
`gh issue create` in `ryanbreen/breenix`), not here — this file stays a
short pointer to what's current. Live turn-by-turn ARM64/Parallels work
log: `docs/planning/ralph-roadmap.html`.

## Current Development Status

K4 replaces the per-process VMA list with an ordered index and running
resource-limit totals. The [Phase 3 gap plan](../plans/phase3-gap-plan-20261201.md#28-k4-ordered-vma-index-december-6)
tracks the VMA work counters and the five ARM64 compile rows it targets.

The on-box development loop adds a dedicated `userland/` workspace with
`yes` as its first command. PR 3 records [R240 and Mac build and run evidence](../../userland/BUILD-TIMES.md).
The per-program `btest` runner is the next step in the plan.

E24 checksum and scrub acceptance is recorded in
[PR #3050](https://github.com/ryanbreen/breenix/pull/3050): verified data reads,
metadata-fault read-only latching, paced scrub and durable reports on ARM64 QEMU.
Deferred read-fault durability and scrub-count findings are grouped in
[#3052](https://github.com/ryanbreen/breenix/issues/3052); later filesystem milestones
and Parallels/VMware catch-up remain pending.

ARM64 QEMU operator-login is enabled in
[PR #3049](https://github.com/ryanbreen/breenix/pull/3049). The PR records the
operator case results and scoped x86-metal installer results. Disposable
VM fixture credential cleanup is tracked in [#3051](https://github.com/ryanbreen/breenix/issues/3051).

The E24 filesystem rename and format host-record guard repair land through
[PR #3018](https://github.com/ryanbreen/breenix/pull/3018).
The filesystem is named breenfs; the core remains undeclared in the kernel.
The PR records host acceptance and the pending runtime mount integration.

The E24 shared buffer cache lands through
[PR #3013](https://github.com/ryanbreen/breenix/pull/3013), with heap-bounded
allocation accounting and cache-participation evidence on repeated reads.
The PR records scoped R240 acceptance and the ARM runtime coverage gap;
remaining review follow-ups are grouped in
[#3014](https://github.com/ryanbreen/breenix/issues/3014).

The E24 filesystem interface milestone lands through
[PR #2999](https://github.com/ryanbreen/breenix/pull/2999), routing the remaining
filesystem consumers through the VFS. The PR records R240 milestone acceptance
and ARM64 QEMU interface evidence; Parallels/VMware catch-up and full filesystem
acceptance remain pending. Review follow-ups are grouped in
[#3002](https://github.com/ryanbreen/breenix/issues/3002).

Native monitor-derived display modes and owner-mode restoration are implemented
in [PR #2957](https://github.com/ryanbreen/breenix/pull/2957).
The [landing review](../gui/provenance/monitor-modes-2957.md) records native and
ARM GPU/BreenGL acceptance, console disposition under ruling 257, and the
remaining Minor work in [#2991](https://github.com/ryanbreen/breenix/issues/2991).

ARM window-manager catch-up A.3 landed in
[PR #2874](https://github.com/ryanbreen/breenix/pull/2874).
The accepted runtime `0d6a985a` passes the selected window-manager suite 81/81
on ARM64 QEMU and the R240, plus R240 UI testing 108/108 and console 88/88
within 295.3/330 seconds. The PR records the b6 host QEMU fork, measured ARM
margins and blind review dispositions. Remaining Minors are grouped in
[#2904](https://github.com/ryanbreen/breenix/issues/2904); the separate latency
observation remains in [#2872](https://github.com/ryanbreen/breenix/issues/2872).
ARM UI testing is the next catch-up step, A.4.

GUI input polling and terminal repaint cost are addressed by
[PR #2894](https://github.com/ryanbreen/breenix/pull/2894), closing
[#2885](https://github.com/ryanbreen/breenix/issues/2885) and
[#2896](https://github.com/ryanbreen/breenix/issues/2896).
The GPU milestone scope finding is rebutted because E23 coordinator ledger lines
184, 347 and 369 explicitly place I2885 in the GUI timing follow-up and require
GUI apps, UI testing and console proof, satisfied at runtime `abde3fc6` by boots
`20261112T061824Z-metal` (73/73), `20261112T063557Z-metal` (108/108) and
`20261112T064600Z-metal` (88/88), rather than the earlier GPU milestone gate.
Undo ownership completes in 7,041/10,000 ms; retained publication, glyph handling,
diagnostic cost, capture-harness and overhang concerns remain grouped in
[#2897](https://github.com/ryanbreen/breenix/issues/2897).

Gus Kit's host-sequenced collaboration and gesture-scoped Undo land through
[PR #2881](https://github.com/ryanbreen/breenix/pull/2881).
The PR records GUI application acceptance and the retained selected UI result;
validation and observability follow-ups are grouped in
[#2882](https://github.com/ryanbreen/breenix/issues/2882).
Laptop-to-laptop collaboration remains in ARM catch-up A.6.

Frozen UI clocks, causal settling, retained failure evidence and application
scenarios land through [PR #2814](https://github.com/ryanbreen/breenix/pull/2814).
The PR records the 108-case UI result and the coordinator's dispositions for
the gate deviations. Review follow-ups are grouped in
[#2826](https://github.com/ryanbreen/breenix/issues/2826); #2822, #2823, #2824
and #2693 precede E23 under rulings U25, U26 and U27.

The UI test framework trim to 108 guest cases and measured startup costs lands
through [PR #2805](https://github.com/ryanbreen/breenix/pull/2805). The PR records
UI and console hardware acceptance; remaining review cleanup is grouped in
[#2806](https://github.com/ryanbreen/breenix/issues/2806).

Window-manager restart adoption and bounded retained state for E21 step 21.6
land through [PR #2752](https://github.com/ryanbreen/breenix/pull/2752).
The PR records R240 acceptance, including the unchanged memory bound and
Q1's expected selected failure under W10a. Nonblocking calibration, restart
policy and input-retirement follow-ups are grouped in
[#2756](https://github.com/ryanbreen/breenix/issues/2756).

Shared window-manager input, stable-ID focus and resize policy for E21 step 21.4
land through [PR #2745](https://github.com/ryanbreen/breenix/pull/2745).
The PR records hardware acceptance and review repairs; the remaining geometry-version,
timing and repeat-text Minors are grouped in [#2746](https://github.com/ryanbreen/breenix/issues/2746).

Mac cross-compilation and verified prebuilt payload delivery for x86-metal are
in progress in [#2697](https://github.com/ryanbreen/breenix/issues/2697).
The [Mac caller command](../metal/README.md#choose-the-builder-from-this-mac)
prefers host compilation below the build CPU load limit and selects Mac
cross-compilation when busy. Direct boot-host callers keep their host build path.

Native GT 710 BreenGL stage controls, pointer input and boot ribbon for E20.3
land through [PR #2688](https://github.com/ryanbreen/breenix/pull/2688).
The PR records acceptance, review findings and scoped verification.

Native GT 710 BreenGL composition and latched scanout observations for E25
plan step 9.2 land through [PR #2655](https://github.com/ryanbreen/breenix/pull/2655).
The PR records native acceptance and the scoped main-merge verification;
nonblocking review follow-ups are grouped in [#2662](https://github.com/ryanbreen/breenix/issues/2662).

Native GT 710 BreenGL window fronts for E20.1 are tracked in
[PR #2627](https://github.com/ryanbreen/breenix/pull/2627), including the
coordinator-approved intermediate memory accounting and native wait review fix.
Acceptance and landing records live in that PR; nontrivial review follow-ups
are tracked in [#2650](https://github.com/ryanbreen/breenix/issues/2650).

Native GK208B milestone 8 step 8.5 adds isolation, warm-up and MMU recovery
through the shared GPU core in [PR #2587](https://github.com/ryanbreen/breenix/pull/2587).
Its acceptance record reports console 88/88 and GPU 140/140 selected cases at
`9267f979`, with memory reclaimed on both production captures. The full GPU
suite reports 149/170; the remaining cases belong to steps 8.6 and 8.7.
Native stream-limit checks are in
[gt710_stream_overflow_test.py](../../tests/gt710_stream_overflow_test.py).
The PR records hardware acceptance and landing status; remaining review
follow-ups are tracked in [#2590](https://github.com/ryanbreen/breenix/issues/2590).

Native GK208B milestone 8 step 8.1 registers the shared GPU core and native
completion evidence in [PR #2562](https://github.com/ryanbreen/breenix/pull/2562)
([acceptance contract](../gui/gt710-core-acceptance.md)). Formats remain unprobed
until step 8.2; the GPU producer must report 170 ordered admission refusals.
The PR records the review fixes, hardware acceptance and landing status.

Native GK208B milestone 6 PR 6.4 adds concurrent CE contexts and retained
ownership across a killed waiter. Hardware acceptance and landing are recorded
in [PR #2528](https://github.com/ryanbreen/breenix/pull/2528)
([lifetime contract](../metal/gt710-lifetimes.md)). USERD remains shared;
setup/drain cancellation and failure recovery need follow-up. PR 6.5 adds worker-owned quarantine and bounded CE-transport reset
([recovery contract](../metal/gt710-recovery.md)). Its initial hardware capture
`20261027T135647Z-metal` passed; review fixes and their scoped acceptance are
tracked in [PR #2530](https://github.com/ryanbreen/breenix/pull/2530).

The native GK208B milestone 7 host firmware/compiler assets are tracked in
[PR #2490](https://github.com/ryanbreen/breenix/pull/2490), with review follow-up in
[#2491](https://github.com/ryanbreen/breenix/issues/2491). This is source-built
firmware and offline catalogue tooling; graphics execution remains separate
([build and source notes](../../../tools/kepler/README.md)).

The server `resting-state` milestone is in progress in [#2439](https://github.com/ryanbreen/breenix/issues/2439)
and [PR #2437](https://github.com/ryanbreen/breenix/pull/2437). Its six automated S20 cases include
clean test preemption, idle return, one-shot selection, reboot and watchdog recovery,
and one strict authenticated SSH check on the returned install (operator ruling S25). Head `70baf203` passed 6/6 hardware cases; review fixes require scoped acceptance before landing.

BreenGL's B5 catch-up acceptance is complete in PR #2357 for #2348:
geometry queries, settled boot accounting, Parallels vertex reuse and completed
catalogue initialization. At executable head `3841f513`, Parallels and VMware
passed GPU 170/170 and BreenGL 401/401 with memory reclaimed; ARM64 QEMU GL GPU
passed 170/170. After main's #2362 handoff repair, non-GL ARM64 QEMU smoke passed
5/5 and files-io passed 219/219 with both memory records, supplying review M3's
missing evidence. Earlier ARM64 QEMU GL BreenGL evidence and the landing records
are in [device evidence](../gui/provenance/gpu-core.md#b32-complete-landing-validation-after-the-non-gl-handoff-repair).
Review follow-ups remain in #2358.

The server program defines four x86-led efforts in `docs/efforts/path.json`:
`server`, `users`, `filesystem` (Breenix's own copy-on-write filesystem, D1) and
`toolchain` (our own C compiler, assembler, linker and make, D2). Lanes are accepted
on the R240 first and the catch-up brings the VMs to the same bar (D6). Their suites
are skeleton manifests whose cases arrive with the lanes; the plan and the
operator decisions are in `docs/metal/server-plan.md`.

The server `remote-upgrade` milestone lands through #2351:
strict operator SSH and started services within S21's 600-second power-on bound, automatic paired rollback,
and generation failure recovery and reclamation. Physical acceptance, including the bootable SSH-failure
case, is recorded in #2351. Host-key rotation recovery has mocked unit coverage only; physical rotation
verification remains in #2356.

The server `time` milestone is in progress in #2320 on `metal-server/time`:
configured SNTP sources, hourly polling, a first-sync step followed by slewing,
and a UTC hardware RTC with daylight adjustment disabled. Its six host-driven
cases cover source selection, host clock offset, the real hourly poll, reply
sanity, a live negative slew and the RTC after reboot
([suite contract](../suites/README.md#server-host-driven-persistent-categories)).
Acceptance requires the persistent install and its measured cases at the lane head.

The users `accounts` milestone landed in #2247: the shared account library,
administration tools and 18 accounts cases ([protocol](../users/accounts.md)).
The `login` and `admin` milestones are in progress on `metal-users/login-admin`:
one session path for login, su, sudo and bsshd, terminal owners and their revocation
at logout, `ROOT_LOGIN` for remote root logins, set-user-ID su, sudo and passwd, the
sudo policy and the authentication log, with 33 login, ssh, su and sudo cases
([logins and administration](../users/login.md)).

The #2149 repair connects bwm's stdin keys to hotkey matching and makes keyboard
input ready the compositor wait. The #2125/#2143 follow-up makes `run.sh`'s
`--headless` and `--serial` select the VM no-GUI path that Vigil records.

PR #2132 selects the SVGA3D DX GPU core for ordinary VMware console attachment,
gives Parallels' virtio-gpu device to the GPU core, and deletes the
legacy VMware compositor. bwm composes through syscall 416 on ARM64 QEMU
`--gpu-gl`, Parallels and VMware (#2133, #2060), and the `VIRGL_COMPOSITE` route is
retired. Its Parallels CPU0 timer stall (#2137) was the scheduler's timer
re-arm withdrawing pending ticks; PR #2140 repairs it on main and #2132 merges
that branch. Failed device admission also needs firmware diagnostics recovery
(#2134).

PR #2136 checks required ARM64 testing binaries on the disk before starting
the VM, including `--no-build`. The preflight resolves directory symlinks,
honors the first resolved search path, and rejects dangling targets without
normalizing away missing path components (#2127).

PR #2140 keeps a pending ARM64 timer tick when the scheduler re-arms the
timer. `rearm_timer()` moved the deadline one interval ahead on each dispatch,
so a CPU switching more often than once a millisecond lost its ticks; under
the Parallels GPU-core desktop CPU0 fell below the regression guard's line
(#2137). ARM64 procfs sampling records per-CPU tick counts in `/proc/kmsg` at
30-second intervals; the #2140 review follow-up removes the periodic stdout report.

Launcher work enables the VMware host-key path by default for console suite
boots, including multi-suite lists, with loopback VNC and owned watcher cleanup.
The unrelated boot-wait host-test matcher failure is tracked in #2097.

PR #2054 carries the GPU-core handoff and repairs ARM64 scheduler-lock holds
and GPU suite memory accounting (#2056). S37 updates the self-death receipt
contract (#2058) to require one deferral and one reclaim on both architectures.
Idle timer scheduling remains tracked in #2053; #2043's late completion was
measured at the host device in the PR.

Testing-boot work for #2009, #2012 and #1982 waits for BCM5720 DHCP before
loading userspace tests, continuing with a warning if no lease arrives within
60 seconds. Noninteractive tests prefer the attached home disk and use an
embedded read-only ext2 fixture without an attached disk; interactive boots
retain their writable home disk. Fixture consolidation and reproducibility
follow-ups are tracked in #1961 and #2029.

ARM64 testing accounting work (#1958, #1969) withdraws the PTY ioctl fixture
and requires completed retirement of both busy-CPU reclaim receipts. Its
[evidence record](green-program/aarch64-testing/1958-1969-ACCOUNTING-2026-10-18.md)
also records verification of PR #1959's read-only fixture and truncate fixes.

PR #1967 separates the ARM64 boot-test panel from the boot checklist and
restores the display pixels under the moving cursor; its
[retained evidence](green-program/gui/1967-evidence/README.md) includes the
known unrelated strict-gate failures.

PR #1880 enables x86 release kernel optimization; its [evidence record](../efforts/1868-x86-release-evidence.md)
distinguishes diagnostic results from interrupted acceptance. PR #1881 bypasses
the ext2 lock only for root entering virtual mounts; its [scope record](../efforts/1863-dns-config-scope.md)
keeps #1863 open and tracks the remaining writer-lock cause in #1882.

The x86 boot continuation and synthetic kernel Rust entries preserve SysV stack
alignment in PR #1841; [the entry evidence](green-program/process/1841-x86-entry-alignment.md)
records the conditional idle probe and the separate completion-accounting failure (#1854).

The independent bare-metal x86-64 stream is defined in [metal.json](../efforts/metal.json),
with its production boot stages in [the metal boot path](../metal/boot-path.json).

PR #2112's persistent install work now stages slot-paired userland generations for
#2114, retaining generation-local `/etc` and shared `/root` and home data across
upgrade and rollback. Follow-up review repairs completed-install retries, namespace
visibility and path traversal, and strengthens the host rollback and home checks. Its [protocol](../metal/README.md#install-and-upgrade) remains pending
review and a later hardware window.

The R240 disk-root work in [#1972](https://github.com/ryanbreen/breenix/issues/1972)
extends installed-disk console boots to default and suite modes, with a fresh root
installation before each boot and cold raw writeback verification. The
[physical-root evidence](../metal/1972-1973-evidence.md) records the three suite
results and cold disk checks. SOL capture work is tracked in
[#1973](https://github.com/ryanbreen/breenix/issues/1973). The earlier RAM-disk
userspace lane remains documented in [#1702](https://github.com/ryanbreen/breenix/issues/1702).

ARM64 QEMU uses HVF on native Apple Silicon hosts in [#1452](https://github.com/ryanbreen/breenix/issues/1452),
with the testing kernel, production probe and effort suites as its gates. Native
launchers retain the shared QoS launcher and explicit TCG selection
([target configuration](../boot-path.md#arm64-qemu-acceleration)).

Threads P2 implements the assigned C thread interfaces in
`libs/libbreenix-libc` (issues #1302–#1306, #1308–#1310, #1312–#1319).
It runs on the kernel interfaces #1327 added: exit_group ending every thread,
absolute futex waits and requeue, thread scheduling, shared descriptor tables and
CLONE_SETTLS, which starts each new thread on its own static TLS block.
Cancellation and cleanup handlers, atfork handlers, spin locks, process-shared
attributes, and contention-scope attributes remain tracked in #1328.

[PR #1098](https://github.com/ryanbreen/breenix/pull/1098) supplies the Files & I/O
poll/select cases and sync/statfs/fstatfs interfaces. Its suite manifest lists
219 cases; socket multiplexing remains in the networking effort.
Directories & links has its separate suite. Device-failure injection coverage
remains tracked in #1059.

Focus is ARM64/Parallels: teardown/process-lifecycle correctness, SMP
scheduling, and the userland/POSIX compliance stack (dashboard:
https://v0-breenix-dashboard.vercel.app/).

Issue 891: PR 967 makes softirq daemons CPU-local and changes the deferral
self-test to require daemon callbacks within a delivered-tick budget, with
a separate host-starvation outcome. The [round record](green-program/irq-locks/891-KSOFTIRQD-DEFERRAL-2026-09-08.md)
records the ownership/park repairs, wake-deletion and lost-verdict mutations,
and landing gates. The R242 second attempt passes strict aarch64 1/1,
x86 boot-tests 1/1, and parallel x86 5/5. The first attempt's timer
three-backstop FAIL remains attributed to issues 960 and 965. Issue 562's testing-profile loader boundary remains open;
a passing deferral oracle alone does not establish a passing profile boot.

Issue 959: the aarch64 TTY peer-hold harness repair is validated on
`tty/959-peer-hold-after-pr-b`. The control and PR B A/B each passed 20/20;
the forward repair passed strict 20/20, x86 boot-tests, and production-last.
Merge is pending. The [round record](green-program/tty/959-PEER-HOLD-2026-09-08.md)
distinguishes the GDB-reproduced expired PM hold from foreground latency
contamination and does not attribute the historical failures to PR B.

Issue 927: the x86 boot_tests-only fork helpers now run independently of the
testing loader. PR 944's [round record](green-program/process/927-2026-09-07.md)
records fresh integration gates: boot_tests-only, full x86 testing, production,
and one pipe/FIFO oracle guest boot with 30 passing arms and a reaped status of 0.
The initial oracle preflight failure and its capture-drain fixture repair are
retained alongside the passing invocation. The aarch64 matrix remains separate.

## Recently Completed

- ✅ **tracing: sample the diagnostic ring-write families, then double `TRACE_BUFFER_SIZE` (#855)** (branch `tracing/855-ring-window`) — PR-3's `[BXCAP:RING]` reading put the unfiltered window of a dispatching CPU's trace ring at 15-30 ms, three orders of magnitude short of the seconds the failure-capture plan assumed. Sampled the two diagnostic families the issue named (`CTX_DIAG_*`/`DEFER_REQUEUE_*`, `context_switch.rs`) plus a third the original reading missed (`SCHED_DIAG_*`, `scheduler.rs`, found live via GDB after the first boot came back worse, not better); each keeps a registered drop counter so the loss stays visible through `[BXCAP:CNT]`. Sampling alone plateaued at ~900 ms against legitimate, non-diagnostic scheduler traffic sampling must not touch, so the remaining gap was closed with a measured 2x `TRACE_BUFFER_SIZE` increase (1024→2048, +256 KiB `.bss`, arch-neutral). Landed with real margin: 1638-1801 ms across three strict `-smp 4` cortex-a72 boots against the 1000 ms floor, RED reproduced unmodified on `main` (33.6 ms) as the mutation-to-red proof. A same-day review round found and fixed a same-CPU-only ring-read race in the new oracle (T-1, each CPU now self-publishes only its own ring) and cache-line false sharing on three per-CPU sampling counters (T-3). Full accounting: [the round doc](green-program/tracing/855-RING-WINDOW-2026-09-06.md). Not closed by this PR: five other open issues (#522/#537/#588/#628/#816/#847) also live under `kernel/src/tracing/`, so the atlas Tracing row still cannot be marked HIGH on a clean post-merge sweep.
- ✅ **fix(task): non-preemptible reclaim-drain claim closes the x86 production strand, closes #653** (branch `fix/653-reclaim-drain-strand`, Aug 2026) — landed under ruling R55 (operator, 2026-08-26: "do it" on the recommended next arc, #653 named a correctness prerequisite for x86 row removal by P6a). Dual RCA (Opus + Codex Sol, coordinator-reconciled) converged on the mechanism: `RECLAIM_DRAIN_ACTIVE` is a bare boolean claim released only at the last statement of `reclaim_deferred_process_resources()`, and on x86 the sole production context that ever runs a productive pass is `idle_loop()`'s first statement — whose kernel continuation the dispatcher deliberately discards on every ordinary preemption (`setup_idle_return()` restarts idle rather than resuming it). The first timer tick landing inside an owned pass drops the frame carrying `store(false)` and strands the claim for the rest of the boot; `parked=0` proves the pass never even reached its retry-then-park fallback, and the serial's exhaustive `sys_exit` accounting proves idle was the only production caller in the reproduced boot. Five divergences between the two RCA drafts were adjudicated straight from source (Sol's reading of which x86 leg feeds the drain was right, Opus's cohort/gate-literal and owner-stealing proposals were wrong, the fix belongs in place rather than behind a wrapper). Fix: bracket the claim-to-release interval with an arch-neutral preempt-disable/enable pair (interrupts stay enabled — only scheduler handoff defers), cap production pass selections, emit a `[RECLAIM_DRAIN:...]` line so a future whole-boot strand is visible at the source, and add a mutation-tested structural pin on the bracket's ordering. The gate's own drained-quiesce invariants (`resident=0`, `pending=0`, `parked=0`) are red-on-main against the preserved pre-fix serials — the anti-vacuity proof the strand never had — and every pre-userspace pin plus all aarch64 pins stay unmoved, closing a latent identical instance in aarch64's shared drain path as a byproduct. Review found four minor hardening gaps (F1: `pending` bound loosened rather than tightened to exact zero as prescribed, justified by the measured hardware-root residual but non-blocking; F2 documented a census sample that can't distinguish strand from fix by itself; F3/F4 pin gaps in the structural test and the refusal-injection helper) — none blocking. Confirmed independently: beast x86 gate PASS (resident/pending/parked all correct, drain line present), aarch64 service-sequence 50/50 both profiles all buckets zero, strict 20/20, full-test PASS, production-profile boot PASS, Parallels 3/3 zero fault markers, 14 host structural suites green, zero warnings, all five Tier-1 files byte-identical to main. Not closed: the #540 gap — every observation is from the `boot_tests` profile; whether the x86 *production* profile strands identically remains unmeasured.
- ✅ **feat(process): two-event reap/retire join and removal gate — P6a PR-2, closes P6a, discharges DEBT-4 in full** (branch `feat/p6a-pr2-join`, Aug 2026) — the retention half of the ratified decomposition (R53: tranche 3 = P6a alone, operator-ratified 2026-08-25, form: ratified course effective on pre-check pass; PR-2 of two, following PR-1 #652). `ProcessManager::remove_process` splits into an unconditional `take_row_unconditionally` and a gated `remove_row_joined`, reached only from both arches' `complete_wait` reap arm (PM-serialized `claim_reap`, loser gets `Refused`/`ECHILD`, C3) and the retire-drain's retire arm (hands the row back for drop outside the PM/masked window, C8). Four C2 retirement-completion paths are all named and implemented (synchronous release, both `already_terminated` arms, a counted `abandon_unqueued_reclaim`, and park), C4's receipt latch is count-gated and fail-closed, and a new `tombstone_join_oracle` drives both join orders deterministically in one run (no userspace sleep-based driver) with its execution pinned by mutation-tested asserts in all three merge-relevant gates, not just its existence. `COUNTER_COUNT` 83→86 (a disclosed deviation from the ratification's 85 — C2's binding `abandon_unqueued_reclaim` counter requirement wins over the uncommented arithmetic). Two other disclosed deviations: F4 (the C4 latch is keyed on a receipt *count*, not identity — production-safe because every production producer counts, stated in a doc comment) and the oracle standing in for C7's preferred userspace delayed-reap driver (a five-second in-window-reclamation deadline, written down, weaker than a sleeping driver because the loop actively drives the drain). Along the way, discovered and filed **#653**: x86 production deferred reclamation strands (`RECLAIM_DRAIN_ACTIVE` stuck `true`, 18 reclaims leaked) — proven pre-existing on `main` by an A/B probe — but this PR's fail-closed join means those four rows are now retained forever rather than freed-while-stranded as they were pre-PR, so #653 is now a **prerequisite for x86 row-removal correctness**, not merely for x86 evidence; the x86 *production* profile (vs. `boot_tests`) has not been probed and may strand identically, unmeasured. Landed after a three-round review: round 1 found 2 blocking (B1: the new oracle's execution and literal were pinned in no merge gate; B2: x86 retention was never sampled after a live reap) plus 5 non-blocking (F3-F7, all closed); round 2 closed B1/B2 but found a new B3 (the write-down mischaracterized the row retention itself as pre-existing, when only the underlying strand is — the retention is this PR's fail-closed behavior); round 3 (ruling R54, operator-approved "docs-only round 3, then land" after the two-round hard-stop) corrected all three affected texts (the x86 gate script, PLAN.md, and #653 itself) to the accurate causation plus the unprobed-production-profile disclosure, proved mechanically to be the only change (comment-only script diff, byte-identical stripped bodies). Evidence: aarch64 SS-gate 50/50 boots both profiles all buckets zero, strict 20/20, full-test 108/108, prod-profile boot PASS, Parallels 3/3 zero fault markers, 30-minute soak with retention returning to and holding zero (aarch64 only — x86 bounded, not zero, per #653), beast x86 gate PASS with the two new retention literals pinned exactly at their measured (non-zero, #653-attributed) values, eleven structural suites 341/341, zero warnings both build profiles, all five Tier-1 files byte-identical to main. DEBT-4 is now fully discharged (parts i/ii/iii all done); #540 gets a re-scope comment naming the finding, not a close.
- ✅ **feat(process): `RowState` derived accessor and tombstone-keyed lookup migration — P6a PR-1, discharges DEBT-4 parts (ii)+(iii)** (branch `feat/p6a-pr1-rowstate`, Aug 2026) — landed under ruling R53 (tranche 3 = P6a alone, operator-ratified 2026-08-25, form: ratified course effective on pre-check pass), which bound the pre-check's nine conditions (C1-C9) as acceptance criteria and split the tranche into two separately-gated PRs; this is PR-1. Migrated all 53 raw keyed `self.processes.get`/`get_mut` lookups (corrected from the spec's 52-count regex, which missed `reparent_children_to_init`'s already-`&`-keyed `get_mut`) onto two named predicates: `live_row`/`live_row_mut` (tombstone-BLIND, zombie-VISIBLE — `RowState::Zombie` still passes, so `waitpid`'s scan and the repeat-exit detector keep seeing terminated-unreaped rows; a liveness predicate here would have made every child unreapable) and `row_including_tombstones_mut` (2 call sites: `claim_reap`, `note_row_retired`). `RowState` itself has no stored field anywhere — `Process::row_state()` derives it purely from `(state, reaped)`, so census B (`OPAQUE_THREAD_STATE_STORES`) cannot fire by construction, closing C5 mechanically rather than stylistically. C1 and C9 were both independently re-derived rather than taken from the PR body: C1 by planting both mutations (a live query made tombstone-visible, a reaper site made tombstone-blind) and confirming the ratchet reddens singly on each; C9 by planting a raw lookup in the worst rustfmt-wrapped, comment-interleaved shape the census's wrap-tolerant token walk could face, and confirming it's still counted. Retention is verified byte-for-byte unchanged: `remove_process`'s body diffs identical against `main`, still unconditional, still the sole removal site, with `claim_reap` and `remove_process` adjacent under one PM acquisition on both arches so the tombstone window is never observable — no join logic, no new removal producer, PR-2 scope untouched. Evidence: aarch64 service-sequence gate 50/50 boots both profiles all buckets zero, strict-gate `ITERATIONS=20` 20/20, prod-profile boot test PASS (futex oracle seam absent as expected), beast x86 PASS with all pinned oracle literals byte-identical to pre-migration values, Parallels 3/3 zero fault markers, zero kernel warnings on both build profiles, all eleven structural suites green (338 tests, teardown_structure 61→63). PR-2 (the two-event join + removal gate, conditions C2/C3/C4/C7/C8) follows separately per the ratified decomposition and does not merge until this PR is confirmed green on `main`.
- ✅ **fix(sched): the blocking-state inventory closes at ten primitives, closes #580 (DEBT-3)** (branch `fix/580-blocking-inventory`, Aug 2026) — every non-fixture blocked-state publication now goes through the blocking-primitive family: `kthread_park` and `WaitQueueHead::prepare_to_wait` converted to call it, `Thread::set_blocked` deleted outright (zero residual refs), and two stale `#[allow(dead_code)]` suppressions removed from live code (14 production callers, not dead) rather than left to hide the class. The DEBT-3 register's original "dead pair" claim is retracted as false when filed, not merely stale, and the inventory is restated at ten entry points; a `pub(crate)` census blind spot that hid `prepare_to_wait_checked` is closed by dropping the visibility filter from the census predicate. Landing-slot review (F1) found the identical defect one module over — `Process::set_blocked` at `process.rs:393` carried the same stale `#[allow(dead_code)]` over two live callers (SIGSTOP path) — and it is fixed in the same PR rather than filed and left standing. Gates: aarch64 service-sequence 50/50 boots both profiles all buckets zero, Parallels 3/3 zero fault markers, beast x86 build clean, 9/9 ratchet mutations red singly. Pre-existing unrelated flake found mid-run and filed rather than absorbed: **#646** (kernel-stack-ownership oracle counting-window artifact, reproduces on `main`). `Scheduler::block_current`'s remaining incompleteness (doesn't dequeue/clear `blocked_in_syscall`; 14 callers open-code it) filed as **#647**, carried to P9's acceptance as still-owed. Q1 (whether this closes or merely unblocks #580) decided as a **scoped close**: the inventory + census-visibility half of #580 is done; the admission-interlock half is carried forward to P9 acceptance citing this PR.

- ✅ **fix(aarch64,sched): mint CPU identity under masked interrupts — per-CPU stack custody at the producer** (PR #TBD, branch `fix/prb-producer-custody`, Aug 2026) — a five-round arc RCA'd and repaired the #635 `PERCPU_STACK_ALIEN` specimen family at its producing write: `schedule_from_kernel` read its CPU index one line above `disable_interrupts()`, a pre-existing-on-main defect confirmed by diffing `main`'s identical line. The read now happens below the mask, and the class is made unrepresentable by a `CpuId` token (a one-word, `Copy`, no-usize-constructor type) threaded through the pivot and resume adjudication paths, with custody extended to both the SP a CPU pivots onto and the SP it resumes on, and a TOCTOU closure plus custody-aware migration for the foreign-refusal case. 50/50 aarch64 service-sequence gate boots (both profiles) and 3/3 Parallels hardware windows (>=150s each) came back with every gate-failing bucket — 575/576/626/635/641/DATA_ABORT/CLONE_EXEC/STRAND/596/612/609/P5B/UNATTRIBUTED/RESUME_PC_REFUSED/PERCPU_STACK_ALIEN/CPU_IDENTITY_SPLIT/RET_STAGE_REFUSED — at zero. Round 4 review (R51) recorded the honest close-retake: two of #635's three caught specimens (the alien install and its round-3 recurrence) are repaired at source and stay retired; the third (a corrupted live x30 restored via an ordinary `ret`) is not repairable by this producer fix, so **#635 stays open**. #576/#626 share an unrelated ESR fork (a pure TTBR0 read-out) this branch never touches, and their `=0` readings carry no weight against documented ~1% (#576) and ~1.5% (#635) baseline rates — **both stay open**. A disclosed false lead (#644, a falsified poison-trampoline theory) is folded into the PR body rather than hidden.

- ✅ **test(aarch64): positive cfg predicate and ERET-consumer admission close the disclosed detector gaps, closes #643 (E3)** (branch `fix/e3-detector-repairs`, Aug 2026) — closes both items #643 filed against PR #642's unification: the ratchet blind spot (item 1, `test(aarch64): the ratchet sees a bare ERET`) now censuses every `eret` under the resume-PC assembly root by a positive cfg predicate rather than a private re-implemented admission check, failing closed on any bare ERET carrying no disposition; the two unguarded consumers (item 2) are closed in the companion commit — `syscall_return_to_userspace_aarch64` deleted outright (no in-kernel call site, so an admission arm on it could never be shown to fire), `boot.S`'s `tpidr_el1 == 0` early-boot path kept as a documented exemption (no per-CPU record to refuse into, and not a live carrier before any thread has a saved resume PC), and a third live consumer the census surfaced, `context::return_to_userspace` (the first-entry path every boot takes), now admitted through the shared `resume_pc_is_user_dispatchable` window with a fail-closed `RESUME_PC_REFUSED` record on rejection. Every mutation proven singly and reverted per commit. Gates: aarch64 service-sequence 50/50 boots both profiles, every bucket (575/576/626/635/641/DATA_ABORT/CLONE_EXEC/STRAND/596/612/609/P5B/UNATTRIBUTED/RESUME_PC_REFUSED/PERCPU_STACK_ALIEN/CPU_IDENTITY_SPLIT/RET_STAGE_REFUSED) at zero, 3/3 Parallels hardware windows (>=150s) zero fault markers. Discharges exit item E3; only E4 (the operator's x86 ruling) remains open.

- 🚧 **fix(aarch64): T3-G PR3 / PR-A — one resume-PC window for every consumer, and the EL0 arm that was never there** (branch `fix/producer-corruption-family`, Aug 2026) — five sites decided whether a saved resume PC could be executed and each used a weaker test than the kernel's own `resume_pc_is_dispatchable`: three exception epilogues admitted any EL1 target at or above `KERNEL_VIRT_BASE` (half the address space, every kernel stack included), the dispatch ERET admitted anything at or above `0x1000`, the ret-dispatch assembly net had a lower bound with no upper bound and no alignment test, and all four exempted EL0 targets by construction so `frame.elr = thread.context.elr_el1` was written at two producers with no predicate and consumed with none. They now share one macro (`kernel/src/arch_impl/aarch64/resume_pc_guard.inc`), and EL0 has an arm in both languages — Rust at the producers (refuse → deferred SIGSEGV + idle redirect), assembly at the consumers (refuse → cold EL1 trampoline → same SIGSEGV). Every refusal writes a field-keyed `[RESUME_PC_REFUSED:source=…:el0=…:tid=…:pc=…:x29=…:x30=…:sp=…:spsr=…]` record **before** the redirect, and a new per-CPU `[RESUME_PC_CENSUS:…text/kstack/uva/smallint/other…]` classifies resume-PC values at five producer/consumer sites so the corruption rate can be measured independently of the ~1% consumption rate. Six `boot_tests` legs prove it both ways: #635's face (`esr=0x8600000e`, FAR==ELR), #637's (`ESR=0x8200000e from_el0=1`) and #633's (`[PC_ALIGN] ELR=<tid>`) are red before and green after, with disarmed anti-vacuity arms (zero production refusals) and four mutations each reverted before the next — one of which reproduces #576's byte-identical signature (`esr=0x86000005 far=0x0 elr=0x0`) by deleting the EL1 admission. Round 2 (ruling R46) closed a custody hazard the change itself introduced: the frame-less ret-dispatch refusal arm repointed the two per-CPU words that *are* the aarch64 `is_kernel_stack_slot_live()` predicate while the CPU was still executing on the refused thread's kernel stack, and idle's first act is the drain that terminates and reclaims that thread — so the arm now pivots SP to the CPU-owned idle stack **before** those words stop naming the refused stack (ordering ratcheted as a macro-body shape), with a drain-time `[RESUME_PC_CUSTODY:…on_victim_stack=…:named_live=…]` probe and a designated mutation (delete the pivot) that turns the ret-dispatch leg red. Round 3 (ruling R47) fixed the three hazards that firing the arm exposed **in the drain itself**: (a) a CPU could claim and act on *another* CPU's refusal record, terminating whatever that CPU's OWNER-TID canary happened to name — foreign records are now report-only (`[RESUME_PC_CUSTODY:…:FOREIGN_REPORT_ONLY]`), never claimed, left for their owner, which also removes the only actor that could exploit the frame arms' publication-before-departure window; (b) the record published its `source` validity word with a plain store — both macros now `dmb ishst` first, on the cold arm; (c) the refused dispatch had already published its victim as this CPU's current thread, and after the round-2 fix nothing held reclamation back, so the drain now repoints `current_thread_ptr` / `cpu_state.current_thread` at idle **before** the terminate. Each has a designated mutation on the shipped tree: **M6** (act on foreign again) reddens the new leg G — CPU 3 claims CPU 7's record and kills its canary *while executing on that canary's own kernel stack* (`on_victim_stack=1`, `canary_present=0`, progress frozen at 3 vs 29 green); **M7** (repoint deleted) reddens leg F at `current_dangling=1:current_repointed=0`; **M8** (both barriers deleted) reddens the store-barrier ratchet — stated as a structural proof, because QEMU TCG does not reorder stores and no runtime leg can redden from a missing barrier. The round-2 disarmed leg-F serial was superseded (it carried a field from an intermediate build) and the leg was re-run on the shipped tree: 33 opportunities, zero production refusals. **Producer still unnamed; only #633 and #637 close, and only scoped to the defects as filed.** The acceptance battery is stated honestly rather than as a clean sweep: 330 QEMU boots + 3 Parallels, 196/200 GREEN on the clean legs, 50/50 service-sequence, 60/60 strict (the round-1 "100/100 starved" is **withdrawn as a starved result** per review note N7 — its boot wall time matched the clean run, so the `nice -n 19` hogs were never shown to apply scheduling pressure; it counts as 100 further repeat boots at the clean profile) — and **one tracked family face did fire** (clean `cortex-a72` boot 41: `FAR=ELR=0xffff000041139200 ESR=0x8600000e`, `resume_pc_refusals=0`, at a `.bss` address every unified consumer would have refused, with `x30` holding the faulting address and the new census showing `kstack=0` everywhere) — a corrupted live `x30`, not a corrupted resume-PC slot, so **#635 is REOPENED** with that evidence and its gate tolerance untouched, #576/#626 stay open, and PR-B's lead becomes the wrong-pointer/whole-context-restore candidate. One novel field signature from the same battery (`[DATA_ABORT] FAR=0x2 ESR=0x96000005`, clean cortex-a72 boot 97) was filed as **#641** instead of folded into a bucket. Round 4 (ruling R48) fixed the last hazard the review found in the drain — the repoint's guard tested IDENTITY (`published_ptr == victim_ptr || published_tid == Some(tid)`), which is equally true of a thread the CPU is genuinely EXECUTING, and the drain is not idle-only — so the drain now requires DEPARTURE (this CPU is not standing on the canary-named thread's own kernel stack) AND PUBLICATION (this CPU's published identity still names it) to agree with the canary before it terminates, dequeues or unpublishes anything, with both refusals counted by reason and mutation **M9** reddening the new departure ratchet and leg H; it also un-vacuumed the round-3 foreign-drain ratchet, which had stayed green under M6 AND under deleting the early-out outright, and gave legs G/H a gate (`run-aarch64-refusal-drain-gate.sh`, Phase 5 of the boot-tests gate) so they run without a human. Round 4's service-sequence gate FAILED as measured — 49/50, one `cortex-a72` boot on `[DATA_ABORT] FAR=0x2 ELR=0xffff000040846998 ESR=0x96000005 DFSC=0x5 from_el0=0`, field for field #641, off every path the round touched (zero `[RESUME_PC_CUSTODY:`/`[RESUME_PC_REFUSED:` lines in that boot) — and it is NOT re-scored. Round 5 (ruling R49) closed the audit: a third drain refusal reason (`REFUSED_SCHEDULER_UNAVAILABLE`, so a claimed record dropped because the `with_scheduler` closure never ran prints a reason instead of `OK` — production-unreachable, no leg claimed for it), a **field-keyed #641 bucket in the service-sequence classifier that is an ATTRIBUTION and not a tolerance** (`count_641` sits in the same per-profile FAIL condition as #576/#626, with controls proving a non-kernel-text ELR, disagreeing ELRs or `FAR=0x3` all stay `UNATTRIBUTED` and #612 still classifies as #612), and two doc corrections; gates 306/306 suites, 107/107 boot-tests incl. Phase 5, strict 20/20, both builds zero project warnings. **PR-B's lead structural item is pre-registered on #643: stamp the victim tid INTO the refusal record**, because round 4's two-fact agreement still leaves a stale publication agreeing with a stale canary. Removing the `635` tolerance together with hard-failing a production refusal remains the follow-on PR-B. Serials: `docs/planning/teardown-unification/633-635-637-serials/` (per-leg), `docs/planning/teardown-unification/pr3-acceptance-battery-serials/` (every non-GREEN battery boot) and `docs/planning/teardown-unification/pr3-round4-serials/` (the #641 recurrence); gate logs in `pr3-round4-gate-logs/` and `pr3-round5-gate-logs/`.
- ✅ **fix(aarch64): #576/#607 — the zero-PC-jump family's ret-dispatch consumer** (PR #634, branch `fix/607-576-zero-pc-family`, Aug 2026) — admitted only kernel text as a ret-based kernel-dispatch resume PC, completed the outgoing-thread handoff in the inline-switch fallback (#607), and attributed the `0x8600000e` FAR==ELR family to #635 as a temporary field-keyed gate tolerance (ruling R41) after a byte-identical recurrence with zero ret-dispatch refusals proved the register-file shape was producer-family rather than path-proof.
- ✅ **fix(sched): #609 — early kthread never dispatched (`network:early` produces no output, boot stalls on the harness wall clock), closes #609** (branch `fix/609-early-kthread-dispatch`, Aug 2026) — a 2-round campaign whose round-1 falsification was retracted mid-stream (the original "resolver double-dispatch steal" theory did not survive a controlled control run and was pulled rather than shipped): the confirmed mechanism is a steal-fails chain in `run_staged_tests`'s per-subsystem kthread dispatch, fixed alongside an orphaned stack-bitmap lock, a masked idle-reclaim path, and a placement bug that could pick a CPU unable to dispatch the spawned thread (`kernel/src/task/scheduler.rs`, `kernel/src/task/kthread.rs`, `kernel/src/memory/kernel_stack.rs`). Arm A (the joinable #609 reproduction) ran red 12/12 pre-fix and green post-fix; the acceptance instrument is `clean609=0/200` against the retracted r1-era control's ~1/100 recurrence rate, with the strand census widened past its prior idle-identity blind spot using real mutations (never a literal-list ratchet) and the earlier #609 gate tolerance kept removed. B3 review closed out the #612 catch-all bucket as dead. A late R37 kstack-ownership signal seen during closure was independently adjudicated as a counting-window artifact of `kernel_stack_ownership_oracle` (global-pool-counter arithmetic misreading a stack allocated before, and freed inside, the measurement window as `slot_balance=-1`) — not an over-free and not caused by this branch (the r1-era control at `8bcc1999` reproduces the identical shape); filed as **#628** with the serial and arithmetic rather than folded silently into this fix.
- ✅ **fix(sched): #589 — aarch64 sibling-under-starvation stall, deferred-requeue drift** (branch `fix/589-deferred-requeue-drift`, Aug 2026) — a `pending_next` publication/resolution seam plus an always-on strand census closed the #589 bucket outright (0/50, 0/200, and 0/400 against 25/50 on `main`); round-2 review's B1 block on a collateral abort/hang bucket was cleared by a controlled 7-arm partition (M/A/B/C/D/E/F) that isolated the true cause to the injection stimulus's own ~1 kHz inline-schedule drive against #596/#605/#607's already-open code paths — NOT a resolver double-dispatch: arm B (whole resolver + census, stimulus disarmed) ran 49/50 GREEN with zero injection-signature aborts, refuting that hypothesis outright, while arm E (victim kthread alive, injection never armed) reproduced the full collateral profile, localizing the damage to the stimulus itself. Parking the victim on a 50ms timer instead of a per-iteration inline schedule, arming the injection only against an idle outgoing thread, and fixing a scoring-window false-red (report held while a leg is mid-scoring) collapsed the collateral to background rate. Also hardened the gates themselves: field-signature (not exception-type) abort attribution over the union of both abort-record sources, a wrong-profile-kernel preflight guard (#611), the strict gate's stop condition unified with its scoring criteria, and a rate-ceilinged #609 attribution arm (ruling R30). Final acceptance: service-sequence gate 49/50 GREEN with every #589/#596/#575/`0x80000000` bucket at zero; a follow-up 400-boot clean+starved battery found one new wild-context `DATA_ABORT` near `schedule_deferred_requeue` (filed **#612**, present on the resolver-only control at ~1/50 — not fixed here) and two disagreeing-abort-record boots (filed **#613**); R31 review filed both live rather than folding them behind closed #596. Open follow-ups: #607 (null-`scheduler_ptr` branch still doesn't repair/requeue the outgoing thread), #609/#610/#611/#612/#613.
- ✅ **fix(futex): FUTEX_WAIT wait/wake atomicity + timeout, closes #584** (branch `fix/584-futex-wait-wake-atomicity`, Aug 2026) — closed three defects in `kernel/src/syscall/futex.rs`: the value-check/enqueue was not atomic with FUTEX_WAKE (lost-wake window 1), the enqueue-to-`Blocked` publication had a second lost-wake gap (window 2), and FUTEX_WAIT blocked with preemption disabled, pinning a vCPU forever whenever nothing else could run it. Adopted the tree's existing `WaitQueueHead` discipline (per-key waitqueue, value-check/enqueue/publish all inside one bucket lock, matching `prepare_to_wait`/`wake_up`) and added real timeout support (`ETIMEDOUT`) plus a bucket-removal arbiter so a wake-vs-timeout race is lossless. Proven with a forced, non-vacuous oracle (`[FUTEX_RACE_ORACLE:...]`) exercising both windows plus the timeout path, red on `main` via 5 targeted mutations (each isolating one defect) and green on the fix; restored `clonevm_exec_test`'s two-thread post-exec rendezvous per #584's own restore path. B1 review round found and fixed a real production regression the branch had introduced: the oracle driver was launched unconditionally from `init` on aarch64 (and unconditionally from x86 `main.rs`) while its kernel-side arming seam was `boot_tests`-only, so any non-`boot_tests` build (Parallels, VMware, the CLAUDE.md-standard x86 build) wedged `init` before `bsshd` ever started — fixed by making the driver self-limiting (times out/skips cleanly when the seam is unarmed) rather than gating the spawn, reproduced 3/3 on real Parallels hardware pre-fix and re-verified 3/3 green post-fix (`bsshd: listening on 0.0.0.0:2222` in all three). #589 (aarch64 sibling-under-starvation stall) was investigated as a possible related cause and REFUTED by two independent gdbstub state captures showing the stranded threads in `Running`/`Ready` states with empty queues, not blocked in a futex wait — points instead at a scheduler deferred-requeue bookkeeping defect, left open and untouched as its own campaign. #576 (rare EL1 INSTRUCTION_ABORT) also investigated and left open, ALIVE, tolerance untouched — its mechanism (stale/zero `x30` on a `br x1`) is distinct from what PR #600 later fixed.
- ✅ **P4 (T2-c): kernel-stack single ownership + creation-path lock-order parity, closes #579, completes #527's creation-path remainder — tranche 2, phase 4 of the teardown-unification plan, COMPLETES TRANCHE 2** (PR #601, Aug 2026, branch `feat/teardown-p4-creation-parity`) — replaced the five per-process `Box::leak(Box::new(kernel_stack))` sites (both architectures' primary creation paths, both x86 fork paths) with a single publication API, `Thread::publish_to_scheduler()`, that moves `kernel_stack_allocation` to the scheduler-owned copy instead of leaking it; the row's copy holds `None` because ownership moved, not because it leaked. Built out x86's previously aarch64-only two-epoch retirement grace, made x86 `KernelStack::drop` actually unmap and release its 128 frames (behind a fail-closed liveness refusal so a still-named slot is counted and leaked, never over-freed), and replaced the compiled-out (`--release` strips `debug_assert!`) live-slot check with a real, counted, release-mode guard on both arches. Also closed the creation-path PM→SCHEDULER lock-order nesting at six publication sites (the plan named three; `test_exec.rs` carried three more of the identical class), detected at the publication seam itself. Evidence: `KSTACK_OWNER_ORACLE` on both profiles (1000-iteration stress, `allocated == freed`, frame steady-state on x86, zero `Box::leak(Box::new(` census across `kernel/src`), 5 mutations (M1-M5 plus M2′) each turning a real gate RED and reverted, structural suites 222 → 256 tests (re-measured via `cargo test --test <name> -- --list`, all ten files), beast x86 strict/custody/batch/boot-parallel green, aarch64 service-sequence gate 50/50 boots (only pre-adjudicated #589/#555 signatures), clean/starved-gate 100/100 + 99/100 (1× pre-adjudicated #555), strict 3×20 = 60/60, Parallels 3/3 (279/282/280 heartbeats, zero fault markers). Seam adjudication (rule 5): ONE PR — reverting the ownership commit alone conflicts (compile failure) in `process/creation.rs`, `boot/test_disk.rs`, `test_exec.rs`, `arch_impl/aarch64/syscall_entry.rs`; the whole-series revert applies cleanly. **Tranche 2 (P3 #587, P4 #601, P5a #590, P5b #595) is now complete.**
- ✅ **P5b: `sys_clone` init-group admission refusal, closes #527/#464 part 2 — tranche 2, phase 4 of the teardown-unification plan** ([PR #595](https://github.com/ryanbreen/breenix/pull/595), Aug 2026, branch `feat/teardown-p5b-init-death-policy`) — `sys_clone` derives the parent's effective thread-group id and, immediately after that derivation and before `allocate_pid`, consults the init authority: if a designated init exists whose effective TGID equals the derived one, the call returns `EINVAL` having allocated no PID, kernel stack, thread, or row. Admission rule only, not a death policy (P12 is separate). Held on #575 (cleared), then held a second time on #596 (cleared by the #596 fix PR merging first); merged main into the branch to carry both the elr_el1 fix and the new 25-boots/profile gate default, resolving two textual conflicts (the service-sequence gate script's bucket accounting, the PLAN's gate-description paragraph) by combining both branches' additions rather than dropping either. Re-verification on the merged branch: service-sequence gate at the new default (50 boots) PASSED — 596=0, P5B=0, UNATTRIBUTED=0, GREEN 40/50, pre-existing #589 (9) and #576 (1) attributed; all ten structural suites green (250 tests, two ratchets re-pinned for #596's new functions); one aarch64 boot-test pass. Found the merge had gone stale against a rebuilt ext2 image (init's probe binary predated the merge) and rebuilt userspace + disk image before re-running the gate.
- ✅ **fix(sched): aarch64 inline context save never wrote `elr_el1`, causing a stale-PC ERET resume and the EL1 DATA_ABORT FAR=0x8 in `schedule_from_kernel`, closes #596** (branch `fix/596-context-switch-x25`, Aug 2026) — `aarch64_inline_schedule_switch` saved `x19–x30 + sp` but skipped `elr_el1`, so the ERET dispatch path (which resumes at `elr_el1`, unlike the ret path's `x30`) could resume an inline-saved thread at a stale prologue PC left over from its previous exception-path save; the asm now writes `str x30, [x0, #264]` atomically with the register save on every exit path, and `restore_kernel_context_inline` resumes inline-saved threads at `x30` by construction. Forced oracle proven red on main-equivalent code (6/6 boots) and the field-exact fault (`FAR=0x8 x25=0`) reproduced from the designated mutation; service-sequence gate at the new 25/profile default (50 boots) shows 596=0, divergence counter >0 on 17/50 with no forcing knob. Also closes #597's one remaining blocker: the EL1 `UNHANDLED_EC` fatal dump now reads the per-CPU published thread pointer via `current_thread_lock_free()` instead of taking the blocking `scheduler::` lock. Rider: service-sequence gate default `--boots` 10 → 25 per profile (operator directive, 2026-08-18). Found and filed #598, #599 (both pre-existing, not fixed here).
- ✅ **fix(init): uninterruptible block waits close the bwm-EIO/telnetd-stall service-sequence race, closes #575** (branch `fix/575-init-service-sequence`, Aug 2026) — root cause: init spawns `xhci_counters`, `bwm`, `telnetd` back-to-back with no `waitpid`; `xhci_counters`'s quick exit sets `SIGCHLD` pending, and the disposition-blind EINTR predicate (#493) turns that default-ignored signal into an `EINTR` on `bwm`'s in-flight `virtio` block read, which then leaks the request gate via `keep_locked()` — the very next block read (`telnetd`'s ELF) parks forever with no wake source. Fix at the source across all 6 published-command driver sites: interruptible waits converted to uninterruptible (`block_mmio.rs`, `block.rs`, `sound_mmio.rs`, `sound.rs`, `xhci.rs`), plus a latching `wedge()` consulted in `lock()` so a still-possible timeout arm fails bounded instead of hanging silently, plus the disposition-aware EINTR predicate under #493. Proof: forced-race oracle (`block_eintr_oracle`) red on main for both the original single-stage and shipped two-stage forms, 2 mutations red/green as designed, service-sequence gate 200/200, strict 3×20 = 60/60, clean/starved 100/100 each, Parallels 3/3, beast x86 strict 3/3. Filed #591 (device reset/requeue follow-up) and #593 (separate aarch64 init-never-spawns-bsh Phase-2 defect).
- ✅ **P5a: runtime init designation via `designated_init`, identity only — tranche 2, phase 3 of the teardown-unification plan** ([PR #590](https://github.com/ryanbreen/breenix/pull/590), Aug 2026, branch `feat/teardown-p5a-init-identity`) — `ProcessManager::designated_init: Option<ProcessId>` becomes the single init authority, replacing the `ProcessId::new(1)` convention at its four production sites (plus dependent reads) with a structural guarantee: PID 1 is reserved across all eight `next_pid` allocation sites, and init is built off-table through a held-publication ticket (fallible image → row inserted → thread created not-yet-runnable → ticket redeemed only once PM validates the ticket names a live PID 1) so a failed init creation is deterministically retryable instead of silently mis-designating whichever process got a low PID. Also replaced the userspace boot-shell's magic-PID (`getpid() == 2 || 3`) contract with a renumbering-proof `--init-shell` flag. Ships no fatal-behaviour change deliberately (identity only, policy is P5b/P12's job). r1: 13/13 ACs met or disclosed. r2 F1 closed the one live defect found: `hold_init_publication`'s threadless-row failure arm now routes removal through `remove_process` itself (clears `designated_init`, records retirement, bumps `ROW_REMOVAL_EPOCH`) instead of a raw `self.processes` removal, closing a hypothetical row-authority bypass on the failure path — verified on both the diff and a real aarch64 gate boot (mutation red with the exact expected marker, no oracle PASS). Evidence: 3+ mutations red including the removal-site census (9/9 `self.processes` mutation sites pinned), beast x86 strict 3/3 twice plus batch + boot-parallel, clean/starved-gate 100/100 both rounds, aarch64 strict 60/60 (3×20, all PASS), launcher streak 10/10 (inject_retries=0, after cleaning up self-caught contamination), Parallels 3/3 twice (VM stopped). Disclosed deviations D-R7..D-R12 and AC-7/AC-11 substitutions; found and filed a pre-existing #575 Phase-2 EIO plus new #588.
- ✅ **P3: exec detach + clone/exec admission — tranche 2, phase 1 of the teardown-unification plan** ([PR #587](https://github.com/ryanbreen/breenix/pull/587), Aug 2026, branch `feat/teardown-p3-exec-detach`) — clears `inherited_cr3`/`thread_group_id` at every exec commit point (preserved on every exec failure), plus a parent-`Live` admission check with non-runnable publication and a third `Creating` dispatch arm restoring the two-arm dispatch to three, closing the wrong-victim-after-exec class and the mid-creation dispatch class together. Landed per the 2026-08-16 tranche-2 re-ratification (`docs/planning/teardown-unification/P3-RERATIFICATION-2026-08-15.md`) after a three-round campaign (r1 B1-B6, r2 N1-N5, r3 D13/x86-gate correction). AC verdict: 9/13 fully met, 2 met-with-caveat (AC-6's page-table-alloc/stack-alloc arms not yet driven for field preservation; AC-7's futex evidence exercises but can't discriminate a stale key), AC-10 met on aarch64 / blocked on x86 by #567, AC-12 blocked on x86 by #567. Regression-clean vs r2 (ratchets re-run 36/50/25/4/57/5, 0 failed, no assertion weakened, all five Tier-1 files byte-identical to main). A/B verdict: not adverse — matched 100-run samples both sides under designed starved conditions, main and branch both 100/100, no new unfiled signature on the branch (the one r3 failure is pre-adjudicated #576; other failures attributable to filed #536/#586). Revert story verified two ways (`git diff | git apply --reverse --check` and `git revert --no-merges`, both exit 0) per rule 5. Four bonus production-defect fixes landed alongside the phase; filed #583, #584, #586.
- ✅ **aarch64 exec-path PM/SCHEDULER lock-order fix + strict-gate exec smoke, closes #527 and #569** (branch `fix/527-exec-lock-order`, Aug 2026) — restructured the exec path's lock acquisition so PM and SCHEDULER are always taken in the same order (receipt-shift pattern), removing the latent inversion that would deadlock the moment a blocking site was added to either lock's critical section; moved the exec smoke test off init's liveness path onto its own assertion so the strict gate directly verifies exec succeeds rather than inferring it from init staying alive, and preserved failing serials for triage. Also fixed #569 (an unconditional ARMv8.1 `MSR PAN,#0` faulting as an undefined instruction pre-UART on Cortex-A72, now guarded behind an `FEAT_PAN` runtime check). BR1 (the exec smoke's timing headroom) measured and resolved: 0.4–0.6s of a 16.5s deadline. r3/r4 review passes found two issues and filed them as pre-existing rather than fixed here: #575 (init bwm-EIO/telnetd stall, reproduced pre-smoke) and #576 (rare EL1 INSTRUCTION_ABORT ELR=0 in spawn, ~2/324 across three attribution baselines, signature present on both branch and main). Evidence: beast 3/3 + custody clean, clean-gate 100/100, starved-gate 100/100, Parallels 3/3 across two commits, strict gate 3×20 plain + full 99/99.
- ✅ **PR-D: kloopbackd pump kthread + generalized ISR-safe wake — 4th and final PR of the #545 design, closes #545** (branch `fix/545-loopback-pump`, Aug 2026) — root cause: `LOOPBACK_QUEUE` was drained only from syscall paths, never from the general kernel idle loop, so once the last userspace thread blocked in `recv()` the queue was permanently un-pumped and the thread never woke. Fix: a dedicated `kloopbackd` kernel thread pumps the queue independent of syscall activity, plus an arch-neutral `wake_thread_any_context` generalizing the aarch64 ISR-safe buffered wake to x86, a BH/softirq context-accounting split, a truthful `WakeOutcome` with assertable-zero wake-loss counters, and a narrowed drain guard. Five-round hardening: r1 fixed offline-CPU wake placement; r2 split the accounting; r3 fixed a pre-existing final-ACK-lost race between the TCP accept publish and pending-removal (ordering-proven) plus an RST-storm bug; r4 corrected attributions; r5 fixed two more pre-existing bugs found along the way — a first-run dispatch livelock (PM-guard try-lock added before `schedule()` on both entry paths) and a no-CR3 dispatch fail-open where a SIGKILLed child's thread was IRETQ'd to ring 3 on the parent's CR3 and the parent wrongly blamed for the resulting fault. Proof scope is stated honestly in the test comments themselves: aarch64 carries the deterministic necessity proof (red on main), x86 carries a userspace regression test (red under wake-path fault injection) plus the wake-loss counter gate. Acceptance: x86 strict gate 10/10 (0 hangs, 0 livelocks) + aarch64 99/99, clean-gate 100/100, starved-gate 100/100, Parallels 3/3, all at `fed61ce9`, with only a label-only commit (`e79e549c`) since. Deferrals: #560, #567, #568, #569.
  - Campaign arc: A (gate honesty, [PR #565](https://github.com/ryanbreen/breenix/pull/565)) → B (context-switch routing/rollback, [PR #558](https://github.com/ryanbreen/breenix/pull/558)) → C (typed net-lock guard, [PR #566](https://github.com/ryanbreen/breenix/pull/566)) → D (this entry) — closes [#545](https://github.com/ryanbreen/breenix/issues/545).
- ✅ **PR-C: typed net-lock guard replaces no-op x86 IRQ primitives, closes the same-CPU net-table deadlock class** (Aug 2026, part of the #545 4-PR sequence) — `net::irq_save()`/`irq_restore()` were real DAIF masking on aarch64 but compile-time no-ops on x86_64, so nine spin-locked net statics (TCP_CONNECTIONS, TCP_LISTENERS, SEQ_COUNTER, ARP_CACHE, ARP_PENDING_QUEUE, NET_CONFIG) had zero exclusion on x86: a thread holding one could be interrupted into the inline-dispatched NetRx softirq, which reacquires the same lock on the same CPU and spins forever. Replaced both free functions with a typed, `!Send`, `#[must_use]`, Drop-released `NetLockGuard`: on x86 a real bottom-half disable (Linux `spin_lock_bh` equivalent, via the existing per-CPU softirq count so `irq_exit()`'s dispatch predicate goes false while held; `cli` was rejected because masking IF=0 across the TCP state machine would blow the interrupt-path timing budget), on aarch64 unchanged DAIF read/mask/restore. Also closed two unguarded raw `.lock()` call sites (`ipc/poll.rs`, `syscall/socket.rs`) structurally, by making `TCP_CONNECTIONS`/`TCP_LISTENERS` module-private behind `pub(crate)` accessors, so a future unguarded external lock is a compile error, not a review miss.
  - **Round-2 closure**: review found the guard's coverage incomplete — `LOOPBACK_QUEUE` and `DEFERRED_TX_QUEUE` were still locked from both thread context and the NetRx softirq with no exclusion, the exact same deadlock class, directly on the #545 loopback path (idle-loop drain takes `LOOPBACK_QUEUE` with IF=1/preempt_count==0, an IRQ lands, `irq_exit` dispatches NetRx on the same CPU, its `send_ipv4` spins on `LOOPBACK_QUEUE` forever — no panic, no log); `CURRENT_PACKET_SRC_MAC` had the same shape with a smaller window. All three now use the established discipline (guard bound first so it releases last, explicit early `drop()` of the inner mutex guard, no logging or cross-lock calls held under it). The round-1 coverage ratchet had certified completeness against a hand-authored 6-static list written by the same PR it gated — exactly how those three statics stayed invisible to it — so it was replaced with a static enumerated straight from source (every `static NAME: <type>` under `kernel/src/net` whose type names `Mutex`/`RwLock`, atomics excluded on purpose), each required to be either guarded-by-construction or on a documented thread-context-only allowlist (empty today), with a discovery-floor canary so a blind enumerator (path-scope or parser regression) can't silently stop protecting anything; the same discovered set now also feeds the hardirq-surface ratchet.
  - Five structural, function-scoped ratchets (no line-number anchors, per the `teardown_structure.rs` brittleness lesson) plus a runtime boot test (`net_lock_guard_masks_interrupt_source`, both arches) that raises NetRx under a held guard and asserts the real handler is refused and the pending work replays only after Drop — so "the guard is real" is an observed property, not a code-reading claim. Mutation-proven against the real tree (guard removed from a real call site, x86 acquire arm stubbed, `irq_save` reinstated, an unguarded synthetic static planted) — each turned exactly its own test red and nothing else.
  - Re-verified in independent re-derivation at merge time: strict x86 boot gate (`docker/qemu/run-x86-boot-tests.sh`, the PR-A honesty gate) — `x86 userspace gate: PASS - exited=74 expected>=74 nonzero=0 allowlist=0`, frame-custody and page-table-custody counters clean, zero-warning release build. Same run's networking coverage (TCP Socket Test: PASSED, DNS resolution through 3 servers to a real answer, HTTP fetch of example.com: 200 OK) exercises exactly the loopback/deferred-TX/ARP paths the guard now protects.
  - Sequence context: PR-C is the 3rd of 4 in the #545 design (`545-DESIGN-v2`) — A (gate honesty, [PR #565](https://github.com/ryanbreen/breenix/pull/565)), B (context-switch routing/rollback defects, [PR #558](https://github.com/ryanbreen/breenix/pull/558)), C (this entry), D (kloopbackd + generalized aarch64 ISR-safe wake, see the PR-D entry above) — D closes [#545](https://github.com/ryanbreen/breenix/issues/545) itself.
- ✅ **x86 gate honesty: truthful userspace test tally, real exit-code verdict, two genuine bugs found and fixed** (branch `fix/x86-test-gate-honesty`, Aug 2026) — the x86 gates passed on a single grep for the `USERSPACE TEST COMPLETE` liveness marker and a hardcoded "All tests passed" string that never examined `exit_code`, so any of the ~97 userspace test programs could FAIL/exit(1) under a green gate. Added `exit_tally.rs` recording every real process death exactly once (including fault/signal kills, via the `Process::terminate`/`terminate_minimal` choke point, not just `sys_exit`), a parseable `TEST_TALLY:` line, and `scripts/x86-gate-verdict.sh` requiring the tally, the pass/fail marker, and an exit-code floor to all agree, with a two-way empty allowlist (unlisted failure = red, listed-but-now-passing test = also red). Both x86 gate scripts (`run-boot-parallel.sh`, `run-x86-boot-tests.sh`) converted to gate on the computed verdict instead of the liveness marker, plus a corresponding beast `run-x86-gate.sh` wrapper edit applied directly on beast (out-of-repo, documented in the PR). Falsifiability proven three ways: an injected `exit(1)` turns the gate red, an injected segfault turns it red, and a vanished process turns it red. Found and fixed two genuinely broken userspace tests along the way: a kernel-side EPIPE-vs-ENOTCONN ordering bug in TCP `shutdown(SHUT_WR)`, and a test-side register-snapshot bug (`register_init_test` asserted callee-saved registers were zero from inside `main()`, after the Rust runtime had already used them — fixed by snapshotting GPRs at the real `_start` entry point). Prior "full-gate PASS" evidence in this history proved boot completion only, never userspace correctness.
- ✅ **x86 context-switch routing/rollback fixes found day-after #557's ring-transition work — closes #545's D3 prerequisite** ([PR #558](https://github.com/ryanbreen/breenix/pull/558), Aug 2026)
  - Two independent defects, x86-only (`kernel/src/interrupts.rs` is `#![cfg(target_arch = "x86_64")]`). Defect 1: the saved-frame routing predicate carried a conjunct (`process.main_thread.has_started`) that was always `false` for every process created via `create_user_process` — a user thread preempted in kernel mode was misrouted to the userspace restore path and killed with `terminate(-11)`; fixed by making the routing predicate token-identical to the ring-3 enforcement predicate. Defect 2: six early returns in `check_need_resched_and_switch`/`switch_to_thread` returned after `scheduler::schedule()` had already committed the dispatch (ready-queue push, `cpu_state.current_thread`, per-CPU pointer, TSS.RSP0) without rolling any of it back, leaving the recorded current naming a thread that wasn't running; all six now call `abort_dispatch_and_resume` + `set_need_resched`, the same undo `abort_dispatch_and_resume` already did for first-userspace-entry.
  - **OQ1 mechanism**: pinned against a preserved gate run's serial log — idle's kernel frame got saved into thread 20's saved context because defect 2 fired one tick earlier (a save-lock failure left the recorded current naming thread 20 while idle was still executing), then defect 1's misrouting turned the correctly-saved-but-misattributed frame into a fatal refusal. Defect 1 alone would not have fixed that run (it would have silently resumed thread 20 on idle's stack); defect 2 is what prevents the bad save. They ship together on purpose.
  - **Round 2** (post-review) closed two further blockers found in the initial rollback shape: B1 — `abort_dispatch_and_resume` was forcing `Blocked` resume threads to `Running`, silently dropping any wake that landed on them (both waker paths only match `Blocked*`/`Ready`, never `Running`); fixed to read the resume thread's state once and only force-`Running` + dequeue when it was already `Ready`/`Running`, leaving `Blocked*`/`Terminated` untouched. B2 — the `SignalDeliveryResult::Terminated` arm rolled back only scheduler bookkeeping while the saved frame, `TSS.RSP0` and `CR3` still named the just-terminated thread's process; fixed to complete a switch to idle (`setup_idle_return` → `switch_to_idle` → `switch_to_kernel_page_table`) instead, mirroring the existing `RestoreError::KernelFrame` refusal precedent, so no skew remains.
  - **Fault-injection proof (B3)**: a fire-once shim forced the `:308` save-path `try_manager()` fallback to fail; serial shows the injected `Failed to acquire lock to save kernel context for thread 18`, the very next attempt saves *thread 18's own* kernel frame (RIP/RSP match exactly on later restore, no cross-thread skew), and the boot reaches `USERSPACE TEST COMPLETE`/`TEST RUNNER: All tests passed` with 0 panics. Injection patch fully reverted (empty diff) and one clean boot confirmed post-revert. The other five rollback sites (`:271`, `:278`, `:562`, `:899`, `:1064`) rest on the structural ratchets plus a caller-by-caller state-axis audit rather than a second live fault injection.
  - **Gate tables, branch vs main, 10 full-gate boots each** (same direct-QEMU harness as `docker/qemu/run-boot-parallel.sh`, `USERSPACE TEST COMPLETE` marker with a 150s per-boot timeout — the run criterion is a grep for that marker, so it proves boot completion, not correctness of any specific subsystem): branch (`f44b72e6`) 9/10 complete, 1 hang (run 8); main (`980404df`) 9/10 complete, 1 hang (run 5); both hangs show the identical pre-existing signature (endless `entering userspace`/`setup_first_userspace_entry` cycling across threads 11-20, 0 `recv` lines, 0 panics) — confirming that hang class is pre-existing on main, not introduced by this branch, and that the branch does not regress or measurably move it either way. 0 `Refusing userspace restore of kernel frame` and 0 natural `Failed to acquire lock to save kernel context` lines across all 20 boots (which is why fault injection was needed to exercise the rollback path at all). Kthread + x86 frame/page-table custody regression smoke both PASS (`PT_RETIRE_COHORT balance=0`).
  - **Ratchets**: `tests/context_restore_structure.rs` grows 15 → 24 (round 1: routing/enforcement predicate identity + rollback-alternation for the six sites) → 31 (round 2: resume-thread-state-preserving rollback + terminated-arm-completes-switch-to-idle), all function-scoped structural matching with comment/string masking, no line-number anchors. Nine mutations across both rounds each fail exactly one mapped test and restore clean.
  - **Third defect — deferred, not fixed here**: blocking-syscall prologues and their `still_blocked` HLT-loop polls identify "the blocking thread" via the scheduler's *recorded* current thread rather than an authoritative executing-thread identity; if the recorded current ever skews (this PR removes two concrete sources, but doesn't make the invariant tree-wide-enforced), a foreign thread's record gets stamped and its victim hangs permanently. No independent identity exists to switch to today — both `scheduler::current_thread_id()` and `per_cpu::current_thread()` read the same recorded state written by the same dispatcher, and syscall entry itself resolves the caller the same way (`handler.rs:585`). A real fix needs a kernel-stack-derived `current` (Linux `thread_info` shape) plus conversion of ~79 `current_thread_mut()` call sites and 42 `still_blocked` polls across six files, plus an invariant oracle — out of scope for a branch reviewed and gated as two targeted scheduler fixes. Filed as [#560](https://github.com/ryanbreen/breenix/issues/560).
  - Merge commit: `880321a8b24c1b1afafff44e81107c290216cb6e`.

- ✅ **x86 failed-exec address-space release — PR-4b of the #470 plan, closes #573** (branch `fix/573-failed-exec-release`, Aug 2026) — both x86 exec bodies now route a never-published `ProcessPageTable` through custody (`release_mapped_leaves` + `retire_bounded`) instead of dropping the bare `Box<ProcessPageTable>` on the failed/never-published path, closing the leak a corrupt-ELF fixture proved on unmodified main (recorded_pre=3, leaf_recorded=1, but every release counter flat and `PT_ROOT_DROPPED_UNDECIDED` +1 — the non-freeing backstop counted the leak instead of reclaiming it) and fixing an early old-table-take ordering bug found alongside it. Post-fix oracle balances exactly (`tables_returned=recorded_pre+1`, `undecided=0`); mutation (release stubbed) reproduces the baseline leak vector exactly, closing the loop.
- ✅ **x86 exec-path superseded-root custody — PR-4 of the #470 plan, completes the DESIGN-470-v2 §7 PR plan** (branch `fix/470-pr4-exec-walk-deletion`, Aug 2026) — deleted the 174-line generation-blind `cleanup_for_exec` descriptor walk (the last production path freeing page-table memory outside custody), routing x86 superseded exec roots through `release_mapped_leaves` + `retire_bounded` to match aarch64, with a per-frame budget, `RetiredByExecWalk`/`PT_EXEC_WALK_LEASES_UNRETURNED` removed, and a stronger single-body structural ratchet. Split-out follow-ups filed: PR-4b (x86 failed/never-published exec leak, closed by [#573](https://github.com/ryanbreen/breenix/issues/573) above), and the arch-neutral `AlreadyTerminated` abandon-path custody gap at [#572](https://github.com/ryanbreen/breenix/issues/572).
- ✅ **x86 deferred-retirement custody for process page-table frames — PR-3 of the #470 plan, closes #470** (branch `fix/470-pr3-x86-free-path`, Aug 2026) — x86 generalization of the aarch64 deferred-retirement custody pipeline (root-slot custody, receipt-carried superseded roots, normal-context drain with a single interrupt-path epoch stamp), plus nine rider defect fixes; disclosed deferrals tracked at [#545](https://github.com/ryanbreen/breenix/issues/545), [#554](https://github.com/ryanbreen/breenix/issues/554), [#555](https://github.com/ryanbreen/breenix/issues/555), [#556](https://github.com/ryanbreen/breenix/issues/556).
- ✅ **`tests/teardown_structure.rs` structural-anchor hardening follow-up** (closes 9 of the sensitivity regressions found in the #549 review) — fixed the anti-panic guard order on the retire-site validator (F1), the `;`-in-array-type false negative that silently dropped a 10th blocking primitive (F2), the last-write-wins stacked-`#[cfg]` collapse that hid cfg-narrowing (F3), the substring-to-exact-identifier narrowing that let suffix-named scheduler globals bypass the raw-lock ratchet (F4), bare `assert!`/`assert_eq!` short-circuiting `record()` before later checks ran (F5), the residual-pin regex that had contorted kernel-test helper code instead of the other way round (F8), `expected_census` silently summing duplicate anchor keys (F9), the rustfmt-exploded/mid-path-cfg anchor readability (F11), and the vestigial trailing-`(` in `BLOCKING_NAMES` (F12). Re-verified from scratch: 13/13 tests pass with 0 warnings, all 14 designated mutations (M1–M14) fail the mapped test and restore clean, both de-brittling negative controls (C1/C2) stay green, every per-fix and per-family negative control behaved as specified, and the residual line-pin detector stays at 0 hits. Remaining findings (F6, F7, F10, F13, F14) tracked at [#550](https://github.com/ryanbreen/breenix/issues/550).
- ✅ **`tests/teardown_structure.rs` ratchet de-brittle refactor** (operator-approved #470-campaign follow-up) — replaced the 21 hardcoded line-number anchor constants (plus in-validator anchors) with structural/function-scoped anchors, so the ratchets stay mutation-sensitive without a re-sync-with-verification pass on every line-shifting kernel change ahead of PR-3. Re-verified from scratch: 13/13 tests pass with 0 warnings, robust under benign line-shift inserts in 3 unrelated kernel files, all 14 designated mutations (M1–M14) fail the mapped test and restore clean, and the residual line-pin detector drops from 136 hits on unrefactored `main` to 0.
- ✅ **AArch64 leaf-frame custody + exec-path leaf release — PR-2/F4 of the #470 plan** ([PR #547](https://github.com/ryanbreen/breenix/pull/547), Aug 2026, closes the remaining aarch64 F4 scope of [#470](https://github.com/ryanbreen/breenix/issues/470))
  - Leaf-frame custody wired end-to-end through fork/CoW/`External`-conversion, `frame_decref` now fails closed on illegal custody transitions instead of silently no-opping, and aarch64 `cleanup_for_exec` now retires (bounded) + decrefs every mapped leaf via `walk_mapped_pages` instead of ad hoc handling. A process that fails partway through `exec()` now releases the frames it had already mapped for the new image.
  - Also fixes a **pre-existing latent aarch64 user-stack contiguity bug** (`kernel/src/memory/stack.rs`): stack allocation now maps each frame individually so the mapped virtual range always matches the frames actually allocated, found while getting custody accounting to balance exactly.
  - **Honest trade**: borrowed/`External` user-stack frames are never decref'd through the owned-frame path (`GuardedStack::Drop` is a no-op for them) — this eliminates the #470/#528 over-free/corruption class in exchange for a safe, bounded, per-exit leak, deliberately per DESIGN-470-v2 §1.6. Owner-side reclamation of `External` frames tracked as a follow-up at [#546](https://github.com/ryanbreen/breenix/issues/546).
  - Proof: wired custody 92/92, leaf custody oracles 192/192/192, `retire_bounded` lost=0, failed-exec release balanced; mutation-tested (stub-out → oracle fails, over-free reintroduced → fails closed at `live_refused=192`, restore → passes).
  - Gates: aarch64 clean-gate 300/300 0 faults, starved-gate 100/100 0 faults, x86 build clean (0 warnings), Parallels 3/3.
  - Discovered and filed, but does **not** gate this PR: a pre-existing, intermittent x86 TCP-recv scheduler hang (a `recv()`-blocked thread is never woken because the general kernel idle loop doesn't drain the loopback packet queue) — confirmed reproducible on `main` independent of this PR, tracked at [#545](https://github.com/ryanbreen/breenix/issues/545).
  - Merge commit: `926b22e06c0ac8b67727b247a67b722f9d636cf0`.
  - Remaining under #470: the x86 free path (PR-3, requires Tier-2 approval for `interrupts/context_switch.rs`).

- ✅ **AArch64 process page-table root retirement — PR-1c of the #470 plan, closes #470-F3 aarch64 leak** ([PR #542](https://github.com/ryanbreen/breenix/pull/542), Aug 2026, closes the aarch64 half of [#470](https://github.com/ryanbreen/breenix/issues/470))
  - PR-1c of DESIGN-470-v2: aarch64 `retire_bounded` now frees the recorded custody set (leased at allocation by PR-1b's `TableRecorder`) on process exit, only after the proof-gated reclaim pipeline authorizes. x86 exit is unchanged in this PR.
  - Closes `#470-F3` (aarch64 root+table leak), proven via leak-oracle: stub the production retire call → `FAIL` (leak observed), restore it → `PASS`, allocator accounting returns exactly to baseline.
  - **Gate-target-fidelity finding**: PR-1c's first "clean" gate run showed 1 `DATA_ABORT`/89 runs. RCA proved this was not a PR-1c defect — the throwaway gate scripts were building the hardfloat target (`aarch64-breenix.json`, NEON on) instead of the soft-float kernel target (`aarch64-breenix-kernel.json`), re-arming the unrelated #528 NEON/soft-float fault (~1/600 base rate). With the gate scripts corrected to build the soft-float kernel target, PR-1c re-proved clean: 0/2000 clean boots, starved 0/100, beast 3/3, Parallels 3/3 long-window.
  - Merge commit: `600dc2a57e90591f53a132a8e80d566c10902882`.
  - Remaining under #470 at the time: F4 aarch64 exec-leaves (PR-2, since merged as [PR #547](https://github.com/ryanbreen/breenix/pull/547)) and the x86 free path (PR-3, requires Tier-2 approval for `interrupts/context_switch.rs`).

- ✅ **Process page-table custody record — PR-1b of the #470 plan** ([PR #539](https://github.com/ryanbreen/breenix/pull/539), Aug 2026, part 1b of [#470](https://github.com/ryanbreen/breenix/issues/470) — does NOT close it)
  - PR-1b of the ratified DESIGN-470-v2 plan: every process page-table frame is now leased at allocation via `TableRecorder`/`OwnedTableFrames` (the only allocator handed to a process mapper), every `ProcessPageTable` root drop on both arches is classified (`RetiredByExecWalk` or an explicit `abandon(reason)`) and counted unconditionally in every build, and the non-freeing `Drop` backstop only matches/counts — it cannot free. Six new unconditional production counters turn the #470 leak into a measured production number. Behaviour-preserving by construction: `git diff` proves zero `deallocate_frame`/`return_lease` calls added anywhere; dead escape hatches (`mapper()`, `allocate_stack()`, three `deep_copy_*` helpers) deleted and ratcheted gone.
  - Evidence: `cargo test --test teardown_structure` 12/12; `run-aarch64-full-test.sh --boot-tests-only` 92/92 `[BOOT_TESTS:PASS]`; 8 oracle mutations executed and reverted against the real tree, all failing their ratchet/gate as designed; beast x86 gate 3/3 clean, 0/100 clean-host, 0/100 starved (14-hog); Parallels 3/3 long-window green (196/196/207 heartbeats, zero fault markers).
  - x86 disposition-counter runtime observation is honestly disclosed as blocked by a harness gap: kthread-mode x86 gates never spawn/exit userspace (structurally can't exercise the counters), and `mode=full` hangs (`kernel/src/task/completion.rs` missing an x86_64 timeout). Filed as [#540](https://github.com/ryanbreen/breenix/issues/540); x86 wiring verified instead by code review + x86 build + aarch64 runtime parity.
  - Review round 1 findings: zero blocking (mechanism sound, campaign invariants hold, designated mutation set fully covered); three completeness/disclosure findings (exec-failure and `pending_old_page_tables.clear()` unclassified-drop paths; deviation-record omissions) answered directly in the PR; eight `[hardening]` novel-evasion findings appended to [#537](https://github.com/ryanbreen/breenix/issues/537) rather than extending the round.
  - Merge commit: `6d5a15f0e78879c036802a8cd21b5aab0bc117ac`.

- ✅ **Allocator frame ledger — PR-1a of the #470 plan** ([PR #534](https://github.com/ryanbreen/breenix/pull/534), Aug 2026, part 1a of [#470](https://github.com/ryanbreen/breenix/issues/470) — does NOT close it)
  - PR-1a of the ratified DESIGN-470-v2 (1a/1b/1c) plan: O(1) generation-checked frame returns, an unforgeable `FrameLease`, duplicate-at-allocation refusal (`AllocatorCorrupt`, never a silent OOM substitute), and a double-release guard live for every caller on both x86_64 and aarch64.
  - A clean reimplementation, not a patch of the earlier attempt: built from a trap list distilled out of five review rounds on the superseded `fix/470-pr1a-frame-ledger` branch, then its own five review rounds, a class-wide vacuity sweep of the entire test surface, and a landing round under the coordinator's recalibrated designated-mutation merge gate (zero blocking findings; novel-evasion/hardening findings filed rather than extending the round — [#537](https://github.com/ryanbreen/breenix/issues/537)).
  - Evidence: ARM64 clean gate 0/100, starved gate (14-hog) 0/100, 3 consecutive long-window Parallels boots (311/431/415 heartbeats, zero fault markers), all re-run fresh at the landing commit; frame-custody counters (`FRAME_RETURN_REFUSED_DOUBLE`, `FRAME_DUPLICATE_ALLOC_REFUSED`, `FRAME_LOST_CONTENDED`) grep to zero matches across every healthy serial log and fire correctly only under the designated x86 mutation gate.
  - x86 beast full-boot verification is disclosed stale (last run two commits behind the landing commit, no x86 runtime exposure from the intervening changes) and carried in [#537](https://github.com/ryanbreen/breenix/issues/537) alongside eight other non-blocking hardening findings from the landing review.
  - Merge commit: `cde967deefcb889147f951d720571b2d9bddc4b5`.
  - `fix/470-process-root-reclaim` remains open/held for the next tranche; superseded branch `fix/470-pr1a-frame-ledger` deleted.

- ✅ **AArch64 IRQ-resume page-table corruption fixed** ([PR #531](https://github.com/ryanbreen/breenix/pull/531), Aug 2026, closes [#528](https://github.com/ryanbreen/breenix/issues/528))
  - Root cause: compiler-generated NEON `memset` (used for page-table zeroing) ran on hardware-FP kernel codegen. The aarch64 IRQ entry/exit path does not preserve FP/SIMD registers, so an IRQ landing mid-`memset` resumed with a clobbered `q0`, spraying live machine values over the rest of the table — the contiguous 32-byte-boundary tails with 16-byte repeats captured by the Gate-0 discriminator.
  - Fix: split-target architecture. Kernel builds general-regs-only/soft-float (Rust and C, via `-mgeneral-regs-only`), eliminating live kernel `q`/`v` state across IRQ/syscall boundaries by construction (0 FP/SIMD-register operand lines across the entire linked kernel ELF, down from 4,807 at `main`). Userspace is unchanged — hard-float, 142/142 ELFs byte-identical to `main` (SHA-256).
  - Note: userspace FP/SIMD state is *not* preserved across task switches — that EL0↔EL0 exposure is separate and pre-existing, tracked at [#529](https://github.com/ryanbreen/breenix/issues/529). This fix only removes kernel-side FP clobbering.
  - Proven via DECISIVE unmasked proof gate 0/60 (vs. a ~3/35 baseline on the unfixed vehicle), clean gate 0/100, starved gate (14-hog) 0/100, beast x86 kthread 3/3, and 3 consecutive long-window Parallels boots (380/352/366 heartbeats, zero fault markers).
  - Merge commit: `26e96253969426b723fb67aa6ce8b71140f25cfd`.
  - Follow-ups tracked at [#529](https://github.com/ryanbreen/breenix/issues/529) (EL0↔EL0 FPSIMD context-switch preservation) and [#530](https://github.com/ryanbreen/breenix/issues/530) (build-time guard against a kernel build accidentally selecting the userspace hard-float target; portable linked-kernel q/v/d/s ratchet).
  - `fix/470-process-root-reclaim` remains open/held — its oracle found this bug. `repro/528-unmasked` is kept as the proof harness.

- ✅ **Parallels-only init `DATA_ABORT` boot regression fixed** ([PR #525](https://github.com/ryanbreen/breenix/pull/525), Aug 2026)
  - Culprit: CPU0 breadcrumb asm in `aarch64_enter_exception_frame` left behind by the P1 teardown-unification merge ([308c281b](https://github.com/ryanbreen/breenix/commit/308c281b)). Deterministic on Parallels, invisible to QEMU, so it survived every prior gate.
  - Found by the conclusive #519 post-merge demonstration, not by a new bug report.
  - Proven via 0/100 + 0/100 QEMU gates, beast x86 3/3, and 3 consecutive green Parallels boots on `main` at `8ef8575f`.
  - Merge commit: `8ef8575fc98c1355053bee22f0af318a80c00ad5`.

- ✅ **`timer_delay` starved-boot false-FAIL fixed** ([PR #524](https://github.com/ryanbreen/breenix/pull/524), Aug 2026)
  - Fixed via counter-verified host-stall crediting, so a starved boot no longer misreports as a real `timer_delay` failure.
  - Discovered by the #519 post-merge demonstration.
  - Merge commit: `7ad21766d93abc1db6589f84b711ad0b1b331432`.

- ✅ **`exit_kick_protocol_gate` SMP-liveness flake fixed** ([PR #521](https://github.com/ryanbreen/breenix/pull/521), Aug 2026, closes [#519](https://github.com/ryanbreen/breenix/issues/519))
  - Fixed the rare (~1% zero-load) PSCI CPU_ON 3-of-4 CPU bring-up miss that could fail `exit_kick_protocol_gate` with progress-re-armed liveness waits, keyed to the awaited kthread's own execution counters rather than a fixed wall-clock window.
  - Added a periodic resched-SGI re-kick (was one-shot self-heal), a bounded PSCI CPU_ON retry, per-CPU bring-up-stage breadcrumbs, and a 5-8s SMP online-wait with progress lines instead of a single hard timeout.
  - Proven via 0/100 starved (14-hog) + 0/100 clean confirmation runs, plus beast x86 3/3.
  - Merge commit: `306d665c67a42ce792e605759f278eb938ca4cf3`.
  - Follow-ups explicitly rated non-blocking at merge review and tracked at [#522](https://github.com/ryanbreen/breenix/issues/522): multi-target waits use a summed-union window instead of strict per-target windows; the shared Phase-1 ceiling is anchored at kernel entry (a new, if remote, false-FAIL mode on slow-but-healthy boots); six new failure classes no longer match the canonical `exit_kick_gate:.*unresponsive` grep, so gate scripts need widening (C6 audit, 2026-09-07: no in-repo shell-script consumer found; local diagnostics already emit six distinct cause-specific values in the `cause=` field per [docs/polling-allowlist.md](../polling-allowlist.md); external consumers remain unclassified); a latent off-by-one in the new test-helper raw-string scanner.

- ✅ **Teardown-unification tranche 1 (P0+P1+P2) COMPLETE — SIGKILL use-after-free spine closed** ([PR #515](https://github.com/ryanbreen/breenix/pull/515), Aug 2026)
  - P2 (SPINE-1) stops SIGKILL/fault-kill from eager-freeing victim frames, routing the kill path through `exit_process_and_retire` receipt custody + the `EXIT_KICK` expedite SGI, closing the cross-CPU use-after-free tracked at [#491](https://github.com/ryanbreen/breenix/issues/491). This completes **tranche 1** of the `docs/planning/teardown-unification/` phased plan (P0 observability/ratchet + P1 retirement-fence/drain restructure + P2 spine), all three now merged to `main`.
  - Gates: `exit_kick_protocol_gate` deterministic 100/100 (hardened with bounded reservation handshakes + self-heal IPI after a fatal reusability defect found in review — see `docs/planning/teardown-unification/PLAN.md` CHANGELOG); `fork_exit_defer_reclaim_pairing_test` deterministic 100/100 (unblocked by #513, a test observation-race fix); 0 fault/UAF/panic markers across confirmation boots; beast x86 3/3. x86 fault-path findings from review adjudicated non-blocking, tracked at #511.
  - Pre-existing, unrelated flake filed as a follow-up: ARM64 `timer_quantum_reset_aarch64` / `arm64_socket_reset_quantum` fail ~4% at zero load — [#516](https://github.com/ryanbreen/breenix/issues/516).
  - Merge commit: `6003c7a6758a51c4f2092f8a1e3a502432273795`.

- ✅ **PR #418 follow-ups: clone stack ownership, exit-status reporting + GPU DMA lifetime fix** ([PR #494](https://github.com/ryanbreen/breenix/pull/494), Aug 2026)
  - Closes two of #418's tracked follow-ups: [#481](https://github.com/ryanbreen/breenix/issues/481) `Thread::clone` now transfers `kernel_stack_allocation` to the scheduler-owned thread copy on aarch64 (mirroring `fork`), so the child's kernel stack is protected by the two-epoch retirement grace; [#433](https://github.com/ryanbreen/breenix/issues/433) repeat teardown passes on the same process now report the *first-recorded* exit status to `btrt`/waitpid instead of a later pass's parameter, while keeping SIGCHLD/parent-wakeup/`btrt` notification unconditional on every pass.
  - **GPU DMA lifetime fix**, found by this round's own Parallels launcher-test gate, not by review: a spurious `SIGCHLD` (default-ignored, but `check_signals_for_eintr` ignores disposition) aborted an interruptible VirtIO-GPU ctrlq completion wait mid-flight, freeing device-owned DMA buffers while the device still held live virtqueue descriptors; the device's later DMA write poisoned a `linked_list_allocator` `Hole.next` pointer, surfacing as an unrelated EL1 `DATA_ABORT` in `HoleList::deallocate`. Fixed by switching the ctrlq wait to `wait_timeout_uninterruptible`, matching the AHCI precedent. A dual Opus+Codex-Sol RCA converged independently on this root cause. 10/10 clean Parallels launcher-test runs post-fix.
  - Three new issues filed from residuals surfaced during RCA/review: [#491](https://github.com/ryanbreen/breenix/issues/491) (SIGKILL teardown bypasses the hardened exit path — pre-existing eager-free UAF class), [#492](https://github.com/ryanbreen/breenix/issues/492) (fault-exit deferred drain unbounded under IRQ mask), [#493](https://github.com/ryanbreen/breenix/issues/493) (`check_signals_for_eintr` ignores signal disposition — root cause of the GPU fix above; futex/epoll/`wait.rs`/AHCI/`socket.rs`/`time.rs` share the same imprecise check).
  - #464 (designated-init flag + panic-on-init-exit) stays open: reverted after five review findings across three attempts; needs design-first work together with #471. #448 (idle-path CoW-walk drain bound) stays open: three bounded-drain designs each drew a blocking review finding; must be designed together with #492.

- ✅ **Teardown closure: fault-driven exit path quiescence** ([PR #418](https://github.com/ryanbreen/breenix/pull/418), Aug 2026)
  - Follow-through on [PR #417](https://github.com/ryanbreen/breenix/pull/417)'s normal-exit teardown quiescence, extended to the **fault-driven exit path** (SIGSEGV/SIGBUS taken from an aarch64 EL0 synchronous exception), which #417 didn't cover.
  - `quiesce_ttbr0_for_exit()` installed at all 4 EL0 fault sites (data abort, instruction abort, both fault-deferral drain sites), mirroring #417's normal-exit machinery.
  - Idempotent teardown at both entry points (`ProcessManager::exit_process`, `handle_thread_exit`): a narrow `already_terminated` guard skips the second `cleanup_cow_frames()` walk without skipping reparent/SIGCHLD/ready-queue bookkeeping, preserving the single-CoW-decref invariant across sigkill-then-exit, sigkill-then-fault, fault-only, and plain-exit orderings.
  - Single-pid victim quarantine: `Scheduler::terminate_process_threads(pid)` marks and drains every scheduler-owned thread for the faulting process before resource handoff, at all 4 fault sites.
  - Fault exits now always defer the address-space free through the two-epoch grace (no liveness gate); reclaim order in `Scheduler` is grace-first/liveness-last; a new drain site in `schedule_from_kernel` (alongside the existing `sys_fork` drain) lets fault exits reclaim without waiting on a later fork.
  - Plus three standalone correctness fixes: `decode_last_dispatched()` used in anomaly postmortems (was reading a packed tid-and-slot word); kernel-stack liveness sampling reordered to check grace-elapsed first; PID-1 init-child retention on exit made explicit.
  - **Deliberately out of scope** (attempted, found to introduce new blocking defects, stripped back out before merge — see PR body): a `CLONE_VM` thread-group-wide teardown sweep, and a PID-1 "kill init" panic guard. Both tracked as follow-ups below.
  - The full grave/reclaimer structural rewrite (a proper deferred-reclaim subsystem, replacing these two-epoch-grace point-fixes) stays **parked** on branch `fix/teardown-grave`; design record and spec live at `docs/planning/teardown-lifecycle/` on that branch.

## Planned Follow-ups

- 📋 **Owner-side `GuardedStack` reclamation of `External` user-stack frames** (#470 residual leaf leak) — [#546](https://github.com/ryanbreen/breenix/issues/546)
- 📋 **CLONE_VM group seal + exec-time `thread_group_id`/`inherited_cr3` detach** — [#471](https://github.com/ryanbreen/breenix/issues/471)
- 📋 **Designated-init runtime flag + panic-on-init-exit** (design together with #471) — [#464](https://github.com/ryanbreen/breenix/issues/464)
- 📋 **Idle-path CoW-walk latency under IRQ mask** in the `schedule_from_kernel` drain (design together with #492) — [#448](https://github.com/ryanbreen/breenix/issues/448)
- 📋 **Fault-exit deferred drain unbounded under IRQ mask** (`DEFERRED_FAULT_EXIT_BUFFERS` can replay up to 128 passes in one `schedule_from_kernel` call) — [#492](https://github.com/ryanbreen/breenix/issues/492)
- 📋 **`check_signals_for_eintr` ignores signal disposition** (default-ignored signals spuriously interrupt futex/epoll/`wait.rs`/AHCI/`socket.rs`/`time.rs` waits) — [#493](https://github.com/ryanbreen/breenix/issues/493)

Run `gh issue list --repo ryanbreen/breenix` for the full current backlog.

## Native display board inventory (E19 M4 PR 4.1)

PR [#2493](https://github.com/ryanbreen/breenix/pull/2493) carries bounded
GK208B board-table inventory and live EDID over the board-routed DDC port,
with native evidence recorded by the metal capture scorer. Under coordinator
ruling G3, the attached monitor supplies the preferred timing; the PR records
acceptance and landing status. Review follow-ups are in
[#2494](https://github.com/ryanbreen/breenix/issues/2494). Native scanout
allocation, modes and flips follow in later M4 PRs.

## Native preferred display mode (E19 M4 PR 4.3)

PR [#2500](https://github.com/ryanbreen/breenix/pull/2500) programs the live
EDID preferred timing on an owned GK208B core channel and scanout, with native
console geometry and backing. Boot `20261026T225626Z-metal` at `24f9848d`
records console 88/88, GT 710 capture cases 9/9 and a complete 5,242,880-byte
BAR1 comparison. Landing review adds explicit RGB PROCAMP/dither state,
preflight firmware fallback and firmware-write refusal receipts, and limits
bulk pixel diagnostics to test requests. Second-mode switching and A-B-A
flips remain PRs 4.4 and 4.5; nontrivial review follow-ups are grouped in
[#2505](https://github.com/ryanbreen/breenix/issues/2505).

## Native second-mode switching (E19 M4 PR 4.4)

PR [#2507](https://github.com/ryanbreen/breenix/pull/2507) programs the live
EDID low, preferred, low sequence, then restores the preferred console.
Landing repair `e3c5d76f` separates outgoing/incoming supervisor operations,
powers down detached outputs, and recovers the preferred mode after a failed
switch. Missing switch prerequisites retain preferred takeover. Boot
`20261027T001802Z-metal` records the three complete device frames and the
preferred return; the PR carries the scoped console and capture verdicts.
Same-mode A-B-A surface flips remain PR 4.5.

### GT 710 same-mode flips (PR #2509, 2026-10-26)

The R240 capture `20261027T004848Z-metal` records A-B-A at both live EDID
modes, full retained pixel comparisons, suppressed-UPDATE recovery and native
console handoff. The landing collector additionally rejects flip nonces reused
from native takeover, switches or the other mode. Core-channel UPDATEs meet the
step 4.5 gate; NV927C base-channel creation, sustained 60 Hz flipping and
preferred-flip failure recovery remain follow-ups in #2510.
