# Breenix libc: what it relies on beyond ISO C and POSIX

Breenix's C library (`libs/libbreenix-libc`) is written from ISO C, POSIX and
the Linux man pages. This page lists the Breenix-specific kernel interfaces
it depends on, so a change to one of them is checked against libc.

## AArch64: the malloc thread cache's owner is the thread in TPIDRRO_EL0

Added December 2, 2026 (ruling DEV-178(1), PR #3468). The kernel side is in
the [kernel user ABI](kernel-user-abi.md).

- Each thread descriptor holds a malloc thread cache
  (`libs/libbreenix-libc/src/stdlib/alloc_cache.rs`). On AArch64 the cache
  records its owner's thread ID, read from TPIDRRO_EL0, and `malloc`, `free`
  and `realloc` use it only when the caller's TPIDRRO_EL0 holds that ID.
  Other callers allocate from the central heap. Because only one live
  thread runs under an ID, the cache's guard is a plain flag with compiler
  fences: no atomic read-modify-write and no release store per call.
- libc binds a cache to the calling thread at three points: in `startup`
  for the main thread, first thing in a pthread's `entry`, and in the fork
  child hook (`__breenix_after_fork`, through `alloc_cache::after_fork`),
  which rebinds the survivor's cache to the child's new ID only when the
  survivor owned it in the parent. libbreenix's `fork` reads TPIDRRO_EL0
  before the fork system call and records it in the child, where the hook
  takes it (`libbreenix::process::take_fork_parent_thread_id`); the
  exported hook's signature is unchanged. A cache the survivor did not own
  is left unbound in the child.
- What reaches the central heap instead of the cache, correctly and more
  slowly:
  - a raw `clone` without `CLONE_SETTLS`, which keeps its creator's thread
    pointer and so finds its creator's descriptor, but runs under its own ID;
  - a child that such a clone forks: the cache its thread pointer reaches is
    its creator's, which the creator may have been editing when the fork
    copied it;
  - a child of the bare `fork` system call, which skips libc's fork hook, so
    its survivor's cache stays bound to the parent's ID;
  - a signal handler that interrupts its own thread inside a cache edit,
    which sees the cache busy;
  - any thread that reads 0 from TPIDRRO_EL0 (an ID of 0 binds no owner).
- Code a thread runs on a stack it switched to itself (rustc's `stacker`
  segments, `sigaltstack` handlers) is still that thread and keeps its
  cache.

## x86-64: the malloc cache can have multiple callers

PR #3468 kept the acquire compare-exchange and release store on x86-64
because the kernel installed a separate, read-only thread ID only on
AArch64. The x86-64 cache lookup reads the descriptor from `fs:8`
(`pthread::descriptor_from_tp`). `clone` without `CLONE_SETTLS` inherits the
creator's FS base and can run concurrently in the same address space.
`CLONE_SETTLS` and `ARCH_SET_FS` can also select an existing base. The FS
base and the ID stored in the descriptor therefore identify the cache and
can be the same for two different calling threads. A stack-range check
cannot distinguish the callers either. The clone can start on a stack
inside the recorded range, and the owner can switch to a stack outside it.

With the AArch64 flag sequence, two callers can both read `IDLE` before
either stores `BUSY`. Both then enter the same bin and can return the same
slot. Compiler fences and x86 store ordering provide no atomic ownership
transition for that sequence. The acquire compare-exchange allows only one
caller to take `IDLE`, and the release store publishes the edit to the next
caller. x86-64 `GETTID` distinguishes the callers, but using it to authorize
each hit adds a system call to the warm path.

The fork path also depends on this distinction. The child inherits the
saved FS base and its descriptor while it gets a new kernel thread ID.
libbreenix's `fork` records the real forking thread's ID through `GETTID`,
which the x86 cache hook uses for waiter bookkeeping. The copied descriptor
alone cannot establish that the forking caller owned the cache, or that an
inherited central heap hold belonged to its interrupted frame (issue
#3471). The x86 cache registry also lets a prepared fork recover idle sibling
caches using the state those caches publish. An owner-only replacement
needs a cheap, independently sourced thread ID on the cache path and must
account for fork rebind, isolation from borrowed caches and sibling
reservation recovery.

## BREENIX_MALLOC_STATS: why calls took the central heap

Added December 2, 2026 (ruling DEV-186(2a), PR #3468), for measurement runs.

- libc counts each call that leaves its thread's cache for the central heap,
  by operation (`take` for `malloc`, `put` for `free`) and reason, in
  `alloc_cache::CENTRAL_REASONS` order: `no-cache` (no thread descriptor),
  `unbound` (the cache has no owner), `id-mismatch` (the cache is bound to
  another ID than TPIDRRO_EL0's), `busy` (a held cache), `bin` (the owner's
  own batched refill or drain) and `oversize` (a free of a block larger than
  its class keeps). `unbound` and `id-mismatch` are AArch64 only. A call served
  by its own cache is not counted.
- When `BREENIX_MALLOC_STATS` names a file at startup (`malloc_stats::init`,
  from `startup`), libc copies the name, starts counting, and `exit` appends
  one line to that file, after the atexit handlers, in one `O_APPEND` write:
  `malloc-central pid=N comm=NAME take: no-cache=N unbound=N id-mismatch=N
  busy=N bin=N oversize=N put: ...`. A process that ends through
  `_exit` or a fatal signal skips the report.
- `exit` reads the name libc copied at startup, not the environment, so a
  later `setenv` or `unsetenv` on another thread does not change the report
  or race with it.
- A set-ID program ignores the variable: when the auxiliary vector's
  `AT_SECURE` is nonzero, or absent, libc neither counts nor opens the file.
- With the variable unset or empty, or a name of 256 bytes or more, libc does
  not count; a central call pays one load and branch for the counter, and
  `exit` makes no system call for it.
