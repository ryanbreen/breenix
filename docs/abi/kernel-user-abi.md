# Breenix kernel user ABI: additions to the Linux-shaped interface

Breenix user programs see Linux system call numbers, structure layouts and
errno values (the published Linux ABI headers and man pages). This page lists
what Breenix adds on top of that interface. Each addition is additive: a
program written for the Linux-shaped interface runs unchanged, and only code
that reads the addition depends on it.

## Breenix's own system calls: 500 to 503

Linux has no calls of these numbers: 500 (CowStats), 501 (SimulateOom), 502 (TakeOverDisplay), and 503
(GiveBackDisplay). They are for Breenix's own programs alone.

**Changed January 1, 2027.** TakeOverDisplay and GiveBackDisplay had the numbers 431 and 432, which are fsconfig(2)
and fsmount(2) on Linux and now here. A program that takes the display (the window manager, and the suites with a
screen of their own) and the kernel are of one side of that change, or the program does not get the display.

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

## What /proc/pressure counts

The files `cpu`, `io`, and `memory` have the form that the
[documentation of PSI](https://docs.kernel.org/accounting/psi.html) gives. Each time is measured from the event that
begins it to the one that ends it, for the whole system, and not sampled (`kernel/src/task/scheduler/pressure.rs`).

- **cpu.** `some` is the time in which a run queue held a thread. `full` is 0, as documented.
- **io.** `some` is the time in which a thread of a program waited for a disk's request that no signal ends: the
  threads that `procs_blocked` in /proc/stat counts.
- **memory.** `some` is the time in which a thread of a program looked for pages to free, waited for them, or read a
  page back from swap. A page of a file that is read again soon after it was dropped counts for io alone.
- **full**, for io and memory, is the part of `some` in which no processor had another thread to run. A thread of the
  kernel, such as the one that writes pages to swap, counts as one that runs.

## What TASKSTATS tells

The family `TASKSTATS` of generic netlink answers with version 14 of `struct taskstats` for a thread
(`TASKSTATS_CMD_ATTR_PID`), and with the times of a whole process (`TASKSTATS_CMD_ATTR_TGID`), as the
[documentation of accounting](https://docs.kernel.org/accounting/taskstats.html) says. It takes the right to administer
the network. `kernel/src/process/taskstats.rs` has the figures:

- **The delays** for a processor, for a disk's request, for a page from swap, and for memory to be freed, each with
  how often and how long. The one for a processor begins when the thread becomes ready, so no other wait is part of
  it. They are always counted, so there is no kernel.task_delayacct to turn on. Field 42 of
  /proc/PID/stat is the delay for a disk.
- **The rest** of a thread's record: its times, switches, faults, peaks of memory, bytes and calls of I/O, numbers, name,
  nice value, and exit status.
- **Always 0:** the delays from thrashing, compaction, copies on write, and interrupts, the sums of memory over time,
  and the program's file.

Who registers for the records of threads that end gets EOPNOTSUPP.

## What Breenix does not have

Each of these answers as a Linux without that option does.

- **SCHED_DEADLINE.** sched_setattr(2) and sched_get_priority_max(2) refuse the policy with EINVAL.
- **Project numbers.** Every file is in project 0. FS_IOC_FSSETXATTR sets the attributes of a file, and another
  project than 0 fails with EOPNOTSUPP, as on an ext4 without the feature.
- **Setting the version of a file.** FS_IOC_GETVERSION tells it, and FS_IOC_SETVERSION fails with ENOTTY for the owner,
  as on an ext4 with checksums. A tmpfs has no versions (ENOTTY).
- **Triggers of /proc/pressure.** The files are read-only (mode 444), so a program cannot write a threshold to one
  and wait for it with poll(2).
- **Huge pages.** The pool is empty ([sysfs](../fs/sysfs.md#huge-pages-k70)), and so is that of the one memory node.
- **Attributes of files** other than i, a, d, A, S, and, for a directory, D. The others are refused with EOPNOTSUPP.
- **What was evicted, for cachestat(2).** `nr_evicted` and `nr_recently_evicted` are 0. A disk, a part of a POSIX shared
  memory object, and a file that a program serves are EOPNOTSUPP.
- **Timers and sleeps on another process's clock.** clock_gettime(2) and clock_getres(2) answer for a clock from
  clock_getcpuclockid(3). timer_create(2) and clock_nanosleep(2) fail with EINVAL.
- **A count of inodes on BreenFS.** statfs(2) shows 0 of 0, as for other file systems that have no limit, since
  BreenFS makes an inode whenever there is room for one.
- **IP tunnels.** The requests of ip-tunnel(8) find no tunnel (ENODEV), and one that adds a tunnel fails with
  EOPNOTSUPP. So there is no device such as tunl0 or gre0.
- **MMAP_PAGE_ZERO.** personality(2) takes the flag, and page 0 stays unmapped.
- **Clocks that wake a machine.** CLOCK_REALTIME_ALARM and CLOCK_BOOTTIME_ALARM can be read, and a machine that never
  suspends has no use for a timer on them: those fail with EINVAL, as do timers on CLOCK_TAI.
- **Keys of /proc/sys.** A setting that Breenix does not have has no file there, among them
  `net.ipv4.neigh.*`, since a neighbor's address does not age, and `kernel.core_modes`, since no
  process leaves a core file. A setting with one possible value is a file that cannot be written.
- **/proc/PID/syscall on x86-64.** The file is there on ARM64 alone. An x86-64 thread's saved registers do not say
  whether a system call or a fault put them there.
