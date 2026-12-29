# Breenix kernel user ABI: additions to the Linux-shaped interface

Breenix user programs see Linux system call numbers, structure layouts and
errno values (the published Linux ABI headers and man pages). This page lists
what Breenix adds on top of that interface. Each addition is additive: a
program written for the Linux-shaped interface runs unchanged, and only code
that reads the addition depends on it.

## AArch64: TPIDRRO_EL0 holds the thread ID

Added December 2, 2026 (ruling DEV-178(1), PR #3468).

- **What a thread sees.** While a user thread runs at EL0, TPIDRRO_EL0 holds
  its thread ID: the value `gettid` returns to it, as a 64-bit unsigned
  integer. The Arm architecture lets EL0 read TPIDRRO_EL0 (`mrs xN,
  tpidrro_el0`) and not write it, so the value comes from the kernel and not
  from memory the thread shares with other threads. The first thread of a
  process has the process's own ID, as gettid(2) says, and no other thread or
  process has that number.
- **When the kernel writes it.** Each time the kernel puts a thread on a CPU
  it writes the thread's thread pointer to TPIDR_EL0 and its ID to
  TPIDRRO_EL0 together (`install_thread_registers` in
  `kernel/src/arch_impl/aarch64/context_switch.rs`): in the context-switch
  restores, which also dispatch a `clone` or `fork` child for the first
  time (the kernel creates both children ready to resume), at the first
  entry to user mode of a thread created unstarted, and on the ret-based
  dispatch paths. Signal delivery and signal return go back to the same
  thread and leave the register as it was installed. So does `execve`, but
  for one: a thread that did not begin its process gets the process's ID when
  it executes a program (execve(2)), and the kernel writes that before the
  program starts. No other kernel code writes the register
  (`tests/arm64_thread_id_register_test.py`).
- **Clone and fork.** A `clone` child runs under its own new ID whether or not
  it passed `CLONE_SETTLS`; without `CLONE_SETTLS` it keeps its creator's
  TPIDR_EL0 but not its creator's TPIDRRO_EL0. A `fork` child's thread has
  the child's new ID.
- **Older kernels.** A kernel without this addition leaves TPIDRRO_EL0 at
  whatever value firmware or the hypervisor left in it (the architecture
  leaves its reset value unknown), which does not change between threads. User
  code that reads 0 treats the ID as absent; libc and the kernel ship in one
  image, so libc does not run on such a kernel.
- **x86-64.** There is no counterpart. x86-64 has no thread register that
  user code can read and cannot write; libc keeps its compare-exchange guard
  there.

Users of the register: libc's malloc thread caches
([libc ABI notes](libc-abi.md)).
