# Seccomp filters

Kernel wave 2 lane 8, need K51 (rulings DEV-640(3) and DEV-666).

A thread can install a small program, a filter, that the kernel runs on each system call the thread makes. The
filter reads the call's number and arguments and says whether to run it. A filter cannot be removed.

## State

| Interface | State | What a caller gets |
|-----------|-------|--------------------|
| `seccomp(2)` `SECCOMP_SET_MODE_FILTER`, `prctl(2)` `PR_SET_SECCOMP` with `SECCOMP_MODE_FILTER` | Real | The filter runs on each later call of the thread |
| `SECCOMP_FILTER_FLAG_TSYNC` | Real | The process's other threads get the caller's filters too, or the number of a thread that cannot take them, and no thread changes |
| `SECCOMP_FILTER_FLAG_TSYNC_ESRCH` | Real | ESRCH in place of that number |
| `SECCOMP_FILTER_FLAG_SPEC_ALLOW` | Accepted | The same: Breenix has no Speculative Store Bypass mitigation to leave off |
| `SECCOMP_RET_ALLOW`, `_TRACE`, `_ERRNO`, `_KILL_THREAD`, `_KILL_PROCESS` | Real | See below |
| `SECCOMP_GET_ACTION_AVAIL` | Real | 0 for those five actions, EOPNOTSUPP for others |
| `PR_GET_SECCOMP`, and the `Seccomp` and `Seccomp_filters` lines of `/proc/<pid>/status` | Real | 2 with a filter and 0 without; the count of filters |
| `SECCOMP_RET_TRAP`, `_USER_NOTIF`, `_LOG` | Stub | EOPNOTSUPP from `SECCOMP_GET_ACTION_AVAIL`. A filter that returns one ends the process, as seccomp(2) says of an action the kernel does not know |
| `SECCOMP_SET_MODE_STRICT`, `PR_SET_SECCOMP` with `SECCOMP_MODE_STRICT` | Stub | EINVAL |
| `SECCOMP_GET_NOTIF_SIZES` | Stub | EINVAL |
| Filter flags `LOG`, `NEW_LISTENER`, `WAIT_KILLABLE_RECV` | Stub | EINVAL |

`kernel/src/process/seccomp.rs` holds the filters, and `kernel/src/syscall/seccomp.rs` the calls.

## Installing a filter

The calling thread needs its own [no_new_privs](capabilities.md), or CAP_SYS_ADMIN; without either the
call fails with EACCES. Otherwise a user could run a set-user-ID program whose `setuid` call fails and appears to
succeed. Errors come in this order: an unknown flag (EINVAL), the `struct sock_fprog` (EFAULT), its length (EINVAL),
privilege (EACCES), and the instructions (EFAULT or EINVAL).

The kernel reads each instruction once and compiles it to a form of its own, with checked operands. It refuses the
program (EINVAL) unless:

- it has 1 to 4096 instructions, and the last is a return;
- each jump goes forward, to an instruction of the program;
- each load from the call's data is of an aligned 32-bit word within its 64 bytes;
- each scratch memory index is below 16, no constant divisor is 0, and constant shifts are below 32;
- it uses only the instructions a seccomp filter may use: 32-bit loads and stores, arithmetic without modulo, jumps,
  returns of a constant or of A, and TAX and TXA.

Such a program ends after at most as many steps as it has instructions. A thread's filters may hold 32768 instructions
together, counting 4 more for each filter already there; the next one fails with ENOMEM. That bounds each thread, not
each user. A full thread holds about 512 KiB of kernel memory, and no user or process is charged for it. The filters go
when the thread does, although a pidfd or a timer may still name it, so RLIMIT_NPROC, unlimited by default, bounds the
total too.

## Running filters

System call entry on both architectures tests one word of the calling thread's state (`EntryHook`) before it reads the
call. The word is 0 for a thread without filters, and the call goes on. A thread with filters runs each of them, the
newest first. The strictest action wins, in seccomp(2)'s order, and of equal actions the newest filter's data counts.

- **TRACE** stops the thread and tells its [tracer](ptrace.md), if that asked for the event (`PTRACE_O_TRACESECCOMP`).
  The tracer may change the call. Then the filters look at it again, and a second TRACE lets it run. Without such a
  tracer the call fails with ENOSYS.
- **ERRNO** returns the errno, at most 4095, and the call does not run. 0 is a success. An errno that means something
  inside the kernel, such as 512, reaches the program as it is.
- **KILL_THREAD** ends the calling thread. When it is the process's last one, the process ends by SIGSYS.
- **KILL_PROCESS** ends the process by SIGSYS, whether or not SIGSYS is ignored, caught, or blocked.

A filter sees the number as an int, the low 32 bits of the register. The dispatchers match the full register, so a
number with a high bit set reaches no system call but fails with ENOSYS. `arch` is `AUDIT_ARCH_X86_64` or
`AUDIT_ARCH_AARCH64`. Breenix has one system call table, so an `int 0x80` call has the x86-64 numbers and the
x86-64 `arch`. A filter that lists calls to refuse must also name Breenix's own, such as `SPAWN`; one that lists
calls to allow has no such gap.

Fork, clone, and spawn start a thread with its creator's filters, and exec keeps them. Another thread's filters do not
change with them, unless the caller asks for that with `TSYNC`.

## Threads that already run

With `SECCOMP_FILTER_FLAG_TSYNC` each other thread of the process gets the caller's filters, the new one among them, and
the caller's no_new_privs if it has that. A thread can take them when it has no filter, or only filters that the caller has
too. If one cannot, nothing changes, and the call returns that thread's number, or ESRCH with `TSYNC_ESRCH`. A call
that a thread is in goes on, and the filters see its next one.

All of it happens in one hold of the process manager's lock. A new thread is made and published in one such hold too, so none is
missed. A fork lets the lock go while it copies memory: its child takes the filters that the forking thread has when the
child's state is complete. A thread replaces its filters only by a chain that holds them, so one that runs its filters at
that moment reads memory that stays.

## Differences from Linux

- Scratch memory starts at 0. Linux refuses a program that may read a word it has not written.
- `SECCOMP_RET_LOG` lets the call run on Linux; here it ends the process, like the other two missing actions.
- `SECCOMP_RET_USER_NOTIF` without a listener gives ENOSYS on Linux. Breenix has no listeners, and ends the process.

## Sources

- seccomp(2), PR_SET_SECCOMP(2const), PR_GET_SECCOMP(2const), and proc_pid_status(5).
- The rust-lang libc crate (0.2.192) for the BPF, SECCOMP, prctl, and system call numbers. The two `AUDIT_ARCH` values
  are interface facts from the published ABI header linux/audit.h.
- S. McCanne and V. Jacobson, "The BSD Packet Filter" (USENIX Winter 1993), for the instructions.
- A black-box probe on Linux 7.0 (arm64), written from the pages, for what they leave open: which instructions a
  filter may use, division and shifts by X, the start values of A and X, the error order, and errnos above 4095. A second
  one for `TSYNC`: which threads can take the filters, what they get, and what a failure changes.

## Tests

- `tools/process-needs-host-tests` (`k51_*`, in `kernel/src/process/seccomp.rs`): the compiler, the programs, the
  verdicts, and the chain of filters. `tools/signal-host-tests` and `tests/bwm_shutdown.rs`: fork, clone, and spawn.
- The users suite's `proc-dev/seccomp-errno`, `-kill`, `-inherit`, `-tsync`, `-privilege`, and `-refusals` cases
  (`--only seccomp-needs`).
