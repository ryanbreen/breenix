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
