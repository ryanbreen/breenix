# T-C compiler CPU attribution

DEV-298(5), December 6, 2026. The native user-CPU gap follows the hosted
toolchain onto Linux. In the after half, the hosted toolchain used 1.233–1.339×
the distributed nightly’s user CPU on Linux. With the hosted compiler and
its inputs held fixed, Breenix used 0.977–0.984× Linux’s user CPU by row.
Start with C1, a controlled PGO build of the hosted compiler.

## Method

The four workloads are the rig's fresh, offline Cargo builds of bcc, bld, bmake and bobj with the `selfhost` profile.
The prediction is that some of the native user-CPU difference follows the
compiler to Linux. If Breenix still charges more user CPU when the same
compiler and runtime run the same Breenix-target build, that difference
follows the guest environment.

Each of the two source halves, detached main and the measurement head, has
its own Linux run. One sitting runs three alternating guest round pairs per
half. bcc runs once per guest round, and the other packages run three times.
The Linux round also runs the pinned Breenix compiler with its exact driver,
sysroot, libc, loader and bld on a private Linux disk. The crossover invokes
the Breenix-target build through Linux Cargo. A measurement launcher supplies
the private interpreter startup field and translates Breenix's thread-start
calling convention around Linux's ARM64 clone. Ordinary syscalls pass through
without trace stops. Native Breenix keeps its staged Cargo.
The crossover with an ABI adapter is the deviation from the Linux-hosted
rebuild proposed in T-C.

The usage launcher wraps each rustc invocation that emits an artifact. It
records user and system CPU for the compiler and the children it reaps,
including its linker. It also records Cargo's complete child tree separately.
Linux's crossover uses the exiting compiler's wait record. The other legs
use CPU accounting for waited-for children. The Linux trace controller's own
user time stays outside the compiler measurement. The clone translation
can still affect Linux scheduling and the wall and system columns.

For each matched round, let **N** be the distributed compiler on Linux,
**X** the Breenix compiler on Linux, and **B** the Breenix compiler on Breenix.
Each letter denotes the median compiler-tree user CPU of matched successful
sample ordinals in one round.

- **X/N** estimates the penalty that follows the toolchain on a fixed guest.
  It includes build configuration, fork changes, compiler runtime, target
  configuration, sysroot and linker. An optimized-versus-unoptimized build of
  the same fork would isolate PGO.
- **B/X** estimates the guest effect with the same executable, driver,
  runtime, target, sysroot and linker. This includes guest accounting and
  hypervisor effects. Cargo's own CPU is outside the compiler-tree totals.
- **B/N** is the measured native user-CPU gap. Within each round, the
  toolchain's share of the gap in CPU seconds is `(X - N) / (B - N)`.

The wall results use the rig's paired medians. The user-CPU results apply the
same matching and median rules to the compiler-tree metric. The 95% intervals
enumerate the 27 possible bootstrap resamples of the three round ratios.
Three rounds give coarse intervals. A before/after row counts
as moved when its two intervals are disjoint.

## Paired results

The before half was detached `origin/main` at `35bb0df7d`. The after half
was the measurement head at `361a00e73`. The two halves ran in one sitting.
Linux and Breenix started at loads 7.05 and 7.65 before, and 6.66 and 6.77
after, with no restic process. Each of the three legs completed 3 bcc
and 9 each of bld, bmake and bobj in each half.

### Native wall time

These are the rig’s paired Breenix/Linux wall ratios. Intervals overlap
for every before/after comparison.

| Row | Before median [95% interval] | After median [95% interval] | Result |
| --- | ---: | ---: | --- |
| bcc | 1.295 [1.266, 1.309] | 1.291 [1.283, 1.298] | no change |
| bld | 1.289 [1.207, 1.326] | 1.280 [1.261, 1.292] | no change |
| bmake | 1.253 [1.234, 1.258] | 1.248 [1.235, 1.257] | no change |
| bobj | 1.385 [1.343, 1.391] | 1.343 [1.324, 1.357] | no change |

### Compiler-tree user CPU

All entries are paired medians with 95% intervals. An X/N above 1 follows
the Breenix toolchain onto Linux. A B/X above 1 would put excess user CPU
on Breenix with that toolchain held fixed.

| Half | Row | X/N toolchain | B/X guest | B/N native |
| --- | --- | ---: | ---: | ---: |
| Before | bcc | 1.283 [1.261, 1.406] | 0.989 [0.863, 0.994] | 1.253 [1.214, 1.269] |
| Before | bld | 1.263 [1.220, 1.278] | 0.976 [0.954, 1.005] | 1.247 [1.164, 1.269] |
| Before | bmake | 1.232 [1.232, 1.244] | 0.982 [0.966, 0.989] | 1.210 [1.202, 1.218] |
| Before | bobj | 1.364 [1.346, 1.371] | 0.985 [0.956, 0.986] | 1.345 [1.287, 1.351] |
| After | bcc | 1.262 [1.250, 1.275] | 0.983 [0.979, 1.0003] | 1.249 [1.241, 1.250] |
| After | bld | 1.264 [1.260, 1.265] | 0.978 [0.968, 0.989] | 1.237 [1.219, 1.250] |
| After | bmake | 1.233 [1.220, 1.247] | 0.984 [0.972, 0.990] | 1.212 [1.201, 1.221] |
| After | bobj | 1.339 [1.322, 1.354] | 0.977 [0.968, 0.978] | 1.308 [1.293, 1.310] |

In the after half, the toolchain contributes 1.799 user CPU seconds for bcc,
0.685 for bld, 0.771 for bmake and 0.095 for bobj. The corresponding guest
contributions are −0.146, −0.072, −0.064 and −0.009 seconds. The signed
toolchain shares are 109% [100%, 111%], 112% [106%, 119%], 109% [105%, 117%]
and 110% [110%, 114%]. Shares exceed 100% where the crossover uses more
user CPU on Linux than on Breenix.

The toolchain intervals exclude parity in both halves on all four rows.
The guest medians are just below parity, and two guest intervals include
parity across the two halves. Confidence is high that the toolchain is the
dominant source of the measured gap. Confidence in the small apparent
guest advantage is lower. The crossover spans per-platform scheduling and
accounting and still pays Linux's inherited syscall filter and selective
thread-start trace overhead. The after-half crossover translated a median
13, 19, 19 and 6 thread starts for bcc, bld, bmake and bobj respectively.

The six series are in Vigil under `tc-20261206-before-a` and
`tc-20261206-after-a`, each with `-linux`, `-breenix` and
`-crossover-linux` suffixes. The rig sidecars retain the native wall ratios
by round. The retained bbench receipts include the CPU and fault data.

## Evidence and interpretation

The paired sitting used ARM64 HVF, four vCPUs, 2 GiB RAM and each guest's
usual root filesystem. Each half had a fresh Linux disk cloned from the
same pinned Ubuntu 24.04 image, using Linux 6.8.0-147 and the distributed
nightly at `706f244db`. The crossover rustc was `a763a7dd7` with LLVM 20.1.7.
Its executable and driver have SHA-256 prefixes `10a4a9ddaf007` and
`aca2888d951a`. The harness checked the full digests of every crossover
file on both guests against the staged inputs of that half. Both guests
reported 4,096-byte base pages. The preflight emitted an object with the same
compiler on an untimed ARM64 Linux container and exercised six translated
thread starts.

The production Breenix accounting enters system mode for synchronous EL0
exceptions before dispatching faults, and the ARM64 IRQ path separately
marks interrupts from EL0 as system time. This puts the handler's direct
work on the system side of the split. Kernel activity can still affect
user-mode cache and TLB behavior. See [ARM64 exception accounting](../../kernel/src/arch_impl/aarch64/exception.rs)
and [process CPU accounting](../../kernel/src/syscall/rusage.rs).

Linux exposed per-process minor and major fault counts. Breenix exposes
system-wide COW counts and sets the fault fields of `getrusage` to zero.
Those counters have different scopes. Linux's PMU probe returned a
permission error under `perf_event_paranoid=4`. Breenix's production rig
exported IRQ counts and lacked comparable user-cycle or TLB event counts.
The experiment estimates the aggregate guest effect, so the IRQ and fault
counts are descriptive and carry no per-event cost estimate.

The after-half counts below are medians per completed Cargo build. Linux
minor faults follow the toolchain even on the same guest. Timer activity
is higher on Breenix with the same toolchain, alongside similar or lower
charged compiler user CPU.

| Row | Linux minor faults, nightly / fork | Breenix COW faults | Timer IRQs, Linux fork / Breenix fork |
| --- | ---: | ---: | ---: |
| bcc | 156,832 / 828,127 | 1,239 | 14,310 / 31,240 |
| bld | 91,049 / 288,645 | 1,324 | 5,506 / 10,927 |
| bmake | 100,044 / 345,502 | 1,475 | 6,854 / 13,866 |
| bobj | 18,989 / 37,617 | 625 | 811 / 1,469 |

## Recommendation

Start C1 with a matched PGO build of the hosted rustc and LLVM. Keep the
fork revision, LLVM revision, target, runtime, linker and optimization
settings fixed between control and treatment. Train on a separate compile
corpus, then measure the same four held-out rows. The Linux toolchain
contrast also includes allocator/runtime behavior and emitted target work,
so the controlled build is the step that determines how much PGO recovers.

The planning estimate below assumes the build recovers half of the measured
toolchain excess and each recovered user CPU second saves a wall second.
These builds are mostly serial. The full-recovery column gives the
corresponding ceiling under the same model. Each forecast uses the after
half’s per-round matched timings before taking the median.

| Row | Measured after wall ratio | CPU seconds saved at half recovery | Wall reduction at half recovery | Wall ratio at half / full recovery |
| --- | ---: | ---: | ---: | ---: |
| bcc | 1.291 | 0.899 | 10.0% | 1.156 / 1.026 |
| bld | 1.280 | 0.342 | 10.9% | 1.140 / 1.000 |
| bmake | 1.248 | 0.385 | 9.6% | 1.120 / 1.006 |
| bobj | 1.343 | 0.047 | 11.2% | 1.193 / 1.039 |

The build-only setup emitted Cargo’s existing future-incompatibility notice
for the pinned nightly’s `core` package in both source halves. The same
stage inputs were used in both builds.

See [the rig contract](../../userland/bbench/RIG.md) and
[the original T-C proposal](phase3-gap-plan-20261201.md#9-thin-evidence-and-the-one-measurement-that-settles-each-point).
