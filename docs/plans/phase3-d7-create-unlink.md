# Phase 3 D7 create and unlink attribution

Lane S, December 2, 2026. DEV-202(4) asks for per-operation attribution after
D2. The measured code is main `449d4a7e3`, which has the same filesystem and
benchmark code as the later D3 design merge `6496471ae`. The K5 merge
`6596022cb` arrived after the D7 inputs were frozen. The small-files rig
creates 10,000 files with `openat`, one 128-byte `write` and `close` per file,
stats them, and unlinks them. Setup and cleanup sit outside the row timings.
See [the D2 attribution](phase3-d2-foreground-edits.md#pr-2-attribution)
for the earlier sample-based estimates and 22,001 system-wide switches.

## Why the #3485 counter boot stalled

The failed boot's serial stops immediately before the root mount. The failed ELF
from `d2lock-holder-20261202` puts 51,424 bytes in the fixed frame of
`BreenFs::mount_with`. The successful `d2replay-main-20261202` control, which has
the pre-instrumentation parent’s code, and the successful post-revert
profile both use 30,304 bytes. The 96-byte `Profile` member added by `7f1aea562` changed
code generation for the large by-value mount construction. The constructor
reserves its frame before it calls `recover_detailed`, well before it
initializes or takes the mount lock it is constructing. This is a boot-stack
overflow at the recovery cut.

| Emitted stack frame | Failing holder ELF | Post-revert ELF | D7 ELF |
| --- | ---: | ---: | ---: |
| `kernel_main_linked` | 4,400 B | 4,400 B | 4,400 B |
| `fs::vfs::boot::mount_root` | 1,472 B | 1,472 B | 1,456 B |
| `BreenFs::mount_with` | 51,424 B | 30,304 B | 30,320 B |
| `recover_detailed` | 11,024 B | 11,024 B | 11,040 B |
| Lower bound before recovery calls its own callees | **68,320 B** | **47,200 B** | **47,216 B** |

The QEMU direct-boot stack is 65,536 bytes. The failing binary's four live
frames alone exceed that by 2,784 bytes. The space below the stack belongs to
early boot data, including page tables. The failing ELF branches from
`mount_with+0x1d4` to `recover_detailed`, whose prologue goes below the
stack limit. No fault PC was saved. D7 puts its counters in static storage
and allocates the optional event buffers after userspace can start the
benchmark. It leaves `MountLock` and `MountGuard` at their original size.
The ELF comparison is in `stack-cut.txt`. See [#3485][3485],
[the QEMU boot stack](../../kernel/src/arch_impl/aarch64/boot.S#L1271),
and [the mount constructor](../../kernel/src/fs/breenfs/vfs.rs#L3650).

## Rig reference

The five Linux and five Breenix receipts in `d2lock-after-20261202` are
the DEV-196 matched reference used by the D3 forecast. Divide the
small-files row medians by 10,000. The fsync receipt already reports
time per call. The matched Breenix binary was built from `2e92aedd0`,
which has the same Git tree as the D2 merge `449d4a7e3`.

| Operation | Breenix µs/op | Linux µs/op | Breenix/Linux |
| --- | ---: | ---: | ---: |
| `disk.create` | 25.688 | 4.164 | 6.170× |
| `disk.unlink` | 16.750 | 2.650 | 6.321× |
| `disk.stat` | 1.625 | 0.530 | 3.067× |
| `disk.fsync` | 1,753.232 | 545.406 | 3.215× |

The later `k5ahead3-before-20261202` Linux half yielded 4.847 µs/create,
2.625 µs/unlink and 0.569 µs/stat. DEV-202 rounded the create and unlink
times to about 4.6 and 3 µs. The forecast below keeps the exact DEV-196
denominators and uses the D7 capture for cost shares.

## Foreground time per operation

Boot 1 used the four-vCPU ARM64 QEMU rig with HVF at 19:35:47 ET.
Admission load was 3.85/4.51 and restic was absent. The kernel mounted
BreenFS read-write. The stock bbench control measured 22.602 µs/create,
17.025 µs/unlink and 2.084 µs/stat on that guest. The phase-and-allocator
capture used the same workload after the control. Its create was 24.2%
slower and its unlink 3.1% slower than the control. Those differences
include both instrumentation and run-to-run worker scheduling. Use the
measured phase shares to rank work and the paired rig reference to
forecast ratios.

The table is in µs per file. The counter is ARM64 `CNTVCT_EL0` at
24 MHz, or 24 reference ticks/µs. Each of the five syscall columns has
10,000 calls. A nested phase stops charging its parent until it returns.
In 5/5 syscall kinds, the sum of phase ticks equals the aggregate Rust
scope total before rounding. Entry runs from the start of `handle_el0_syscall` through dispatch setup.
Exit runs from the dispatch result to that function’s return. The
architecture wrapper, assembly, and user loop sit in the gap between
the Rust scope and bbench’s wall time.
A phase can include time for which its thread was off CPU. The wake
census measures that separately within the phase's wall-time budget.

| Exclusive foreground phase | openat | write | close | Create/file | unlinkat/file | Stat/file |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Syscall body remainder | 0.1686 | 0.0437 | 0.0151 | 0.2275 | 0.0492 | 1.2872 |
| Rust syscall entry | 0.0027 | 0.0098 | 0.0070 | 0.0196 | 0.0058 | 0.0024 |
| Rust syscall exit | 0.0275 | 0.0222 | 0.0113 | 0.0610 | 0.0063 | 0.0091 |
| Copy pathname | 0.2098 | — | — | 0.2098 | 0.1901 | — |
| Read credentials | 0.0526 | — | — | 0.0526 | 0.0617 | 0.0355 |
| Path walk | 2.8332 | — | — | 2.8332 | 1.8917 | 0.1794 |
| Permission checks | 0.0589 | — | — | 0.0589 | 0.0514 | 0.0320 |
| Fd and open description | 0.3546 | 0.0416 | 0.0616 | 0.4578 | — | — |
| File/vnode allocation | 0.2887 | — | — | 0.2887 | — | 0.0091 |
| Other BreenFS work | 1.2953 | 0.6742 | — | 1.9695 | 1.2409 | — |
| Mount lock acquisition | 2.9874 | 1.3581 | — | 4.3454 | 1.3421 | 0.3300 |
| Foreground materialization | 0.2679 | 0.0977 | — | 0.3657 | 0.0165 | 0.0017 |
| Admission and reservation | 5.5913 | 0.9791 | — | 6.5704 | 3.0910 | — |
| Prepare staged edits | 1.4951 | 0.1760 | — | 1.6711 | 1.7877 | 0.0118 |
| Plan and reserve edit pool | 2.8128 | 0.4352 | — | 3.2480 | 3.8928 | 0.0082 |
| Apply staged edits | 3.2022 | 0.7251 | — | 3.9273 | 3.7528 | 0.0027 |
| Page-cache prepare and publish | — | 0.9013 | — | 0.9013 | — | — |
| Commit-worker notification | 0.0081 | 0.0089 | 0.0157 | 0.0326 | 0.0026 | 0.0001 |
| Close cleanup | — | — | 0.2418 | 0.2418 | — | — |
| Copy 128-byte payload | — | 0.0603 | — | 0.0603 | — | — |
| Rust syscall total | 21.6567 | 5.5332 | 0.3525 | 27.5425 | 17.3828 | 1.9094 |
| User loop and assembly outside the Rust spans | — | — | — | 0.5369 | 0.1707 | 0.1346 |
| Breenix measured wall | — | — | — | 28.0794 | 17.5535 | 2.0440 |
| Linux matched rig reference | — | — | — | 4.1636 | 2.6501 | 0.5300 |

Admission and reservation include the locked parent/victim reads and
COW grant estimates. Prepare stages the operation's reads, encodings
and edit records. Plan reserves tree nodes and count edits against the
pre-edit root. Apply installs the staged edits. Together these cost
15.42 µs/create and 12.52 µs/unlink, or 55% and 71% of the
instrumented rows. Their sum contains both foreground heap work and
any descheduling inside the scopes. The mount acquisition charge is
4.35 µs/create and 1.34 µs/unlink. Direct foreground materialization
accounts for 0.37 and 0.02 µs. Work that the commit worker does under
the same lock can also delay admission. The in-thread worker notification
itself is roughly 0.033 µs/create. See [the staged edit boundary](../../kernel/src/fs/breenfs/ops.rs#L1103)
and [the write admission path](../../kernel/src/fs/breenfs/vfs.rs#L4764).

## Allocator work

The foreground kernel heap shim records the immediate call instruction
and the enclosing phase. The 82 distinct call sites yielded 257
syscall/phase/site combinations, with 0/3,743,030 heap calls missing. A tick total
divided by 10,000 gives reference ticks per file. These times already
sit inside the phase table. Frame backing work below the heap and
allocator work on the commit worker have separate execution contexts.

| Syscall | Allocations/file | Reallocations/file | Frees/file | Counter ticks/file | µs/file |
| --- | ---: | ---: | ---: | ---: | ---: |
| `openat` | 81.764 | 5.980 | 63.756 | 63.37 | 2.640 |
| `write` | 16.228 | 0.226 | 14.687 | 11.67 | 0.486 |
| `close` | 0 | 0 | 4.000 | 2.37 | 0.099 |
| Create total | 97.992 | 6.205 | 82.443 | 77.40 | 3.225 |
| `unlinkat` | 87.128 | 9.845 | 86.489 | 90.92 | 3.788 |
| Stat | 2.022 | 0.172 | 2.008 | 1.41 | 0.059 |

| Syscall | Immediate caller and allocator action | Calls/file | Counter ticks/file |
| --- | --- | ---: | ---: |
| `openat` | `RawVec::finish_grow`, allocate and grow | 58.996 | 30.45 |
| `openat` | `EditPool::clear`, free | 19.288 | 12.43 |
| `openat` | `walk_with_unlink`, free | 12.000 | 3.41 |
| `openat` | `EditPool::want_shells`, allocate | 15.974 | 3.30 |
| `openat` | `Files::apply_prepared`, free | 6.831 | 2.53 |
| `openat` | `BreenFs::new_node`, allocate | 4.040 | 1.98 |
| `write` | `RawVec::finish_grow`, allocate and grow | 14.155 | 4.98 |
| `write` | `MapState::prepare_cache_write`, free | 1.000 | 1.69 |
| `close` | Three `Arc::drop_slow` sites, free | 3.000 | 2.17 |
| `unlinkat` | `RawVec::finish_grow`, allocate and grow | 72.803 | 53.72 |
| `unlinkat` | `EditPool::clear`, free | 29.602 | 15.89 |
| `unlinkat` | `EditPool::want_shells`, allocate | 20.834 | 4.03 |
| `unlinkat` | `walk_with_unlink`, free | 12.000 | 4.00 |
| `unlinkat` | `NamePage::remove`, free | 0.979 | 3.14 |

The generic `RawVec` helper serves several call chains. The phase
tags locate 1.07 µs/create and 1.93 µs/unlink of total allocator work
in planning, plus 0.72 and 0.78 µs in application. Path-walk
allocation accounts for 0.47 and 0.40 µs. The complete caller table
is `boot1/alloc-1.tsv` in the D7 cache. The site column is the saved
ARM64 link register minus four bytes, resolved against that run's ELF.

## Scheduler and wake census

Boot 2 used the same hooks with a larger event buffer. It launched at
19:44:15 ET at load 3.72/4.48. Boot 1 had 114,211 events beyond capacity.
Boot 2 retained 341,401/341,401 records, including 50,000 syscall
starts and the corresponding 50,000 completions. Each timed row's switch count matches the independent
`CTX_SWITCH_TOTAL` delta exactly. The trace identifies the source site,
CPU, and outgoing and incoming TIDs of each switch.

| Count or time | Create, 10,000 files | Stat, 10,000 files | Unlink, 10,000 files |
| --- | ---: | ---: | ---: |
| System-wide context switches | 13,974 | 561 | 2,065 |
| System-wide context switches per file | 1.3974 | 0.0561 | 0.2065 |
| bbench switch-outs, with equal counts back in | 2,154 | 23 | 220 |
| bbench switch-outs during mount-lock acquisition | 2,116 | 19 | 209 |
| bbench away from CPU within measured syscalls, µs/file | 3.055 | 0.024 | 1.422 |
| bbench away from CPU within mount-lock acquisition, µs/file | 2.953 | 0.011 | 1.395 |
| Wait-queue posts, task context | 3,251 | 33 | 514 |
| Wait-queue posts, deferred | 5 | 0 | 1 |
| Ready transitions, inline I/O | 3,158 | 21 | 513 |
| Ready transitions, I/O inbox drain | 902 | 144 | 136 |
| Ready transitions, timer expiry | 294 | 21 | 181 |
| Outgoing runnable-state publications | 183,069 | 160 | 13,117 |
| BreenFS epoch notifications across the guest | 13,346 | 6 | 2,123 |

Create plus unlink account for 16,039 system switches, or 0.802/file
over 20,000 operations. The foreground TID was 136 and the root commit
worker was TID 3. The worker posted 2,204 create and 210 unlink wakes
to bbench through the root mount wait queue on release. Another task
posted three create wakes to bbench on that queue. In the other direction
bbench posted 1,028 create and 304 unlink wakes of the worker through
the same queue. The switch records put 2.953 of the 3.611 µs create
mount acquisition charge and 1.395 of the 1.455 µs unlink charge off
CPU in this boot. A scheduler pass can publish its outgoing running
thread as ready and select it again. The runnable publication counts
include many same-thread picks. Queue posts and ready transitions
describe different edges of the same wake.

The predicted dirty last-close wake was absent in the timed create
loop. On this run bbench issued 10,000 dirty-pool progress signals from
`write`, which report returned charge, and 3,317 create / 2,119 unlink
signals from the edit path with publication requested. A `WakeSignal`
epoch change usually found no registered worker waiter. The worker's
event queue delivered only four of the create edit signals and one of
the unlink signals. Mount-lock release accounts for the observed
thread-to-thread hand-offs in far greater numbers. See
[dirty-pool settlement](../../kernel/src/fs/breenfs/dirty_pool.rs#L242),
[namespace edit completion](../../kernel/src/fs/breenfs/vfs.rs#L2370),
and [sleeping-lock wake](../../kernel/src/sync/sleep_lock.rs#L121).


Boot 3 traced the producer before the scheduler inbox publication.
It launched at 20:07:43 ET at load 3.44/4.31. The rings retained
152,729/152,729 records. Its switch counts of 17,481 create, 553 stat
and 2,035 unlink also matched the scheduler counter in 3/3 rows. It
recorded 1,403/1,403 I/O drain transitions with a matching source.

| Source of the I/O drain transition | Create | Stat | Unlink |
| --- | ---: | ---: | ---: |
| VirtIO block used-ring completion IRQ | 963 | 87 | 131 |
| Sleeping-lock release | 207 | 6 | 0 |
| BreenFS deferred wait-queue post | 6 | 2 | 1 |
| Total | 1,176 | 95 | 132 |

The VirtIO IRQ targeted the commit worker on 915/963 create, 83/87 stat
and 127/131 unlink posts. The remaining device posts targeted bbench.
The raw tape keeps the IRQ CPU and interrupted TID separately from the
target. Boot 3 confirmed that close issued no worker epoch notification
in the timed window. The away-time charge within mount acquisition
rose to 4.030 µs/create and 1.943 µs/unlink in Boot 3. The forecast
uses the lower Boot 2 values.

The three ARM64 QEMU launches were under `breenix-bench-sitting` with
the host slot, at the admission loads above and with restic absent.
The stamped inputs, serial, row receipts, binary traces, decoded
`events.tsv` and caller tables are under
`~/Library/Caches/fastr-rollout/2026-12-02/d7attr/`. The temporary probe
commits are on the local `scratch/d7attr-instrumentation-20261202` branch.
See [VirtIO completion](../../kernel/src/drivers/virtio/block_mmio.rs#L730)
and [scheduler inbox delivery](../../kernel/src/task/scheduler.rs#L6391).

## Ranked fixes and predicted ratios

Each row below is a standalone forecast against the DEV-196 reference.
Let `B` and `L` be the two per-operation medians in the rig table and
`s` the modeled microseconds saved. The new ratio is `(B − s) / L`.
For each candidate the estimated reduction in the 35-row geometric mean
is `1 − (product of ((B − s) / B) for affected rows)^(1/35)`. The
rank uses that reduction per engineer-hour. Hours and recoverable
fractions are planning assumptions. Keep shared time in a single
budget when combining candidates.

| Rank | Candidate | Savings in µs/op, create / unlink / stat / fsync | Create | Unlink | Stat | Fsync | Hours | Geomean gain/hour |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Reuse validated admission and staging inputs | 1.648 / 0.976 / 0 / 0 | 5.774× | 5.952× | 3.067× | 3.215× | 6 | 0.060% |
| 2 | Reuse bounded edit-pool buffers | 0.894 / 1.356 / 0 / 0 | 5.955× | 5.809× | 3.067× | 3.215× | 7 | 0.049% |
| 3 | D3 v2 intent log | 0.863 / 0.896 / 0 / 1,006–1,072 | 5.962× | 5.983× | 3.067× | 1.249–1.370× | 64 | 0.042–0.046% |
| 4 | Shorten commit-worker mount holds | 1.476 / 0.697 / 0.006 / 0 | 5.815× | 6.057× | 3.056× | 3.215× | 10 | 0.030% |
| 5 | Reuse warm path-walk scratch | 0.283 / 0.189 / 0.018 / 0 | 6.102× | 6.249× | 3.033× | 3.215× | 4 | 0.024% |

1. **Reuse the decoded inputs within the admitted edit.** A create
   checks the absent entry and directory before reserving its tree paths,
   then `create_node_prepared_edits` and `add_entry` consult the directory
   and bucket again. Terminal unlink repeats its victim lookup and
   reads the parent, bucket and victim to stage the removals. Keep the
   validated inputs across calls in the same mount hold and share the
   reservation path estimate where the root and generation match.
   Budget `0.2 × (6.5704 + 1.6711) = 1.6483 µs/create` and
   `0.2 × (3.0910 + 1.7877) = 0.9757 µs/unlink` for fewer tree visits,
   decodes and copies. Count repeated reads on the warm path and force
   a pressure retry that changes the root. Keep fallible planning and
   namespace checks before apply. See
   [create admission](../../kernel/src/fs/breenfs/vfs.rs#L7139) and
   [unlink edit staging](../../kernel/src/fs/breenfs/ops.rs#L2073).
2. **Reuse the existing edit pool across adjacent edits.** `EditPool::clear`
   keeps 16 shells and two leaf/five internal spares. The measured
   `want_shells` still allocates roughly 16 per open and 21 per unlink.
   Recycle a bounded working set within the existing pool, with
   pressure release and the existing fallible reserve contract.
   Budget half of the plan/apply heap charges
   `0.5 × (0.9583 + 0.6419 + 0.1082 + 0.0800) = 0.8942 µs/create`
   and `0.5 × (1.9331 + 0.7787) = 1.3559 µs/unlink`. A host oracle can
   count allocations and verify both refusal and successful edit output.
   See [EditPool::clear and its reserve calls](../../kernel/src/fs/breenfs/btree.rs#L1033).
   Design detail (DEV-39(2), #3590): the bounded working set is one
   kernel-wide idle set that each pool hands its shells and spares to when
   an operation ends, not a set inside each transaction's pool, because a
   pool inside a frozen or long-idle transaction is out of reclaim's reach
   and one set per mount adds up. The `breenfs-edit-pool` shrinker
   (`btree::release_idle_nodes`) is the pressure release.
3. **Keep D3 third by expected gain per hour and first for fsync.**
   Its approved design budgets 8.625 and 8.955 ms per 10,000 creates
   and unlinks. The resulting predictions are `(25.688 − 0.8625) / 4.164`
   and `(16.750 − 0.8955) / 2.650`. Fsync becomes
   `681–747 / 545.406 = 1.249–1.370×`. With the other rows held
   at their references, the modeled geomean falls 2.66–2.91%. Five PRs
   and the format/recovery work motivate the 64-hour estimate.
   D7 finds small direct foreground materialization charges and gives
   D3 no additional credit for lock waits. DEV-202 parks implementation
   pending the ranking decision. See
   [D3 predictions](phase3-d3-intent-log.md#predictions-against-current-main)
   and [#3487](https://github.com/ryanbreen/breenix/pull/3487).
4. **Shorten the worker's mount-lock holds inside existing phases.**
   Start with repeated retention, refresh and recheck work on the
   worker path. Capture those hold sites before changing the amount of
   work done in one acquisition. Coalescing the five publication-queue
   wakes has little reach over the observed mount-lock hand-offs. The
   forecast credits half of the off-CPU mount acquisition budget
   `0.5 × (2.9528, 1.3947, 0.0114)` for create, unlink and stat.
   The 180,232 runnable publications of bbench during create justify a
   scheduler work-count check. The savings budget comes from the measured
   mount waits. Preserve publication fences, wait semantics and worker
   progress. See [the worker loop](../../kernel/src/fs/breenfs/vfs.rs#L6580).
5. **Reduce scratch allocation in a warm name walk.** The path walker
   frees 12 allocations per open and unlink even with resident ancestor
   bindings. Reuse component/stack scratch in one walk while retaining
   symlink, mount and permission revalidation. Budget a tenth of the
   measured path walk `0.1 × (2.8332, 1.8917, 0.1794)` for create,
   unlink and stat. The stat forecast has a smaller absolute budget
   because its measured path walk is shorter. See
   [the byte-oriented name walk](../../kernel/src/fs/namei.rs#L503).

D3 overtakes rank 2 at about 54–60 engineer-hours. Even the leading
standalone changes leave create and unlink near six times Linux.

[3485]: https://github.com/ryanbreen/breenix/issues/3485
