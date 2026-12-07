# T-C compiler CPU attribution

DEV-298(5), December 6, 2026. The four workloads are the rig's fresh,
offline Cargo builds of bcc, bld, bmake and bobj with the `selfhost` profile.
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
  toolchain's share of the gap in CPU seconds is \`(X - N) / (B - N)\`.

The wall results use the rig's paired medians. The user-CPU results apply the
same matching and median rules to the compiler-tree metric. The 95% intervals
enumerate the 27 possible bootstrap resamples of the three round ratios.
Three independent rounds give coarse intervals. A before/after row counts
as moved when its two intervals are disjoint.
