# ptrace

One process, the tracer, can watch and steer the threads of another: it sees each system call and each signal, reads and
writes memory and registers, and says when a thread goes on. `strace` is built on it.

## State

| Interface | State | What a caller gets |
|-----------|-------|--------------------|
| `PTRACE_TRACEME`, `_ATTACH`, `_SEIZE`, `_INTERRUPT`, `_LISTEN`, `_CONT`, `_SYSCALL`, `_KILL`, `_DETACH` | Real | See below |
| `PTRACE_SETOPTIONS` with `TRACESYSGOOD`, `EXITKILL`, and the events for fork, vfork, clone, exec, the end of a vfork, exit, and seccomp | Real | The events |
| `PTRACE_GET_SYSCALL_INFO`, `_GETSIGINFO`, `_SETSIGINFO`, `_GETEVENTMSG`, `_GETSIGMASK`, `_SETSIGMASK` | Real | |
| `PTRACE_GETREGSET`, `_SETREGSET` with `NT_PRSTATUS`, and `NT_ARM_SYSTEM_CALL` on ARM64 | Real | The general registers, and the number of the call |
| `PTRACE_GETREGS`, `_SETREGS` | Real on x86-64 | The same registers. ARM64 has neither request, as on Linux |
| `PTRACE_PEEKDATA`, `_PEEKTEXT`, `_POKEDATA`, `_POKETEXT`, `process_vm_readv(2)`, `process_vm_writev(2)` | Real | |
| `__WALL`, `__WCLONE`, `__WNOTHREAD` of `wait4(2)` and `waitid(2)` | Real | Stops of traced threads, beside the caller's own children |
| `TracerPid` and the state `t` in `/proc/<pid>/status`, and `t` in `/proc/<pid>/stat` | Real | |
| `PTRACE_SINGLESTEP`, breakpoints, `/proc/<pid>/mem`, other register sets, and what else only a debugger needs | Not there | EIO, and EINVAL for a register set |
| `PTRACE_O_SUSPEND_SECCOMP` | Not there | EINVAL |

`kernel/src/process/ptrace.rs` holds what a traced thread's row knows and the rules of its stops, without a lock, so that
host tests can drive them. `kernel/src/syscall/ptrace.rs` has the requests and the stop itself, and
`kernel/src/memory/foreign.rs` reads and writes another process's memory.

## Who may trace whom

`ProcessManager::may_access` decides, and nothing else does: for attach, `PTRACE_TRACEME`, each look into the memory of a tracee,
`process_vm_readv`, `process_vm_writev`, `pidfd_getfd`, and what `/proc` keeps to a process's owner (`maps`, `environ`, `auxv`, `exe`, `cwd`,
`fd`, and `kernel_output`). Its answer rests on credentials, tracers, and exits, which change only under the process
manager's lock. The caller holds that lock from the question until the tracer is on the row or the memory is taken hold of.

- A process with CAP_SYS_PTRACE may trace each process, init included.
- Without it, the caller's real user and group ID must equal the target's real, effective, and saved ones, the target must be
  dumpable, and its permitted capabilities must be among the caller's.
- A process is not dumpable once its effective IDs have changed, while it runs a program that its caller could execute and not
  read, and after `PR_SET_DUMPABLE` with 0. So a set-user-ID program that already runs is closed to the user who started it.
- Nobody traces a thread of its own process, a thread that has a tracer, or a process that has ended (EPERM).
- For `PTRACE_TRACEME` the parent becomes the tracer. The child asks for that itself, so only capabilities that the parent
  lacks stand against it.
- **A traced thread that executes a set-user-ID program** runs it with its own IDs, unless the tracer had CAP_SYS_PTRACE when it
  attached. The tracer that attaches just before the exec comes under the same rule, and one that attaches after it
  meets a process that is not dumpable.

The seccomp filters of the tracee see a call after the tracer does, so a tracer cannot take a call past them by changing its number.

## Stops

A stop is a state of the thread's row (`Trace::stop`), and the thread sleeps in the kernel until the tracer answers it. These are the
ways out, and each leaves the thread running or ended:

- The tracer lets it go on (`PTRACE_CONT`, `_SYSCALL`, or `_DETACH`).
- **The tracer ends**, whichever way. The end of its thread lets go of each thread it traced, and kills those attached with
  `PTRACE_O_EXITKILL`.
- **The tracee is killed.** SIGKILL ends each stop, and the thread stops no more on its way out. A call at whose start it
  stands is not made.
- **Another thread of the tracee executes a program.** That ends the thread as it does one that is not traced, and the thread
  that executes takes the number of the first one. `PTRACE_GETEVENTMSG` gives the number it had.

A traced thread that has ended is told to the tracer first, whatever the tracer does with SIGCHLD: a tracer that ignores it
waits for the end all the same. One of the tracer's threads gets it. The parent hears of it once the tracer has waited or gone. When
the tracer is the parent, one wait does both.

**One function ends a trace**, `ProcessManager::end_trace`, whatever the cause: a detach, a wait that takes the end of the tracee, the
end of the tracer's thread, or an exec, which ends the first thread of the process and takes away the number of the thread that called it. Until then
the trace holds, and nobody reaps the tracee. The function always wakes each thread of the tracer's process and of the parent's that waits
for a child. They look again, and get a status or ECHILD.

A signal ends a wait before anyone knows whether a handler will run, because the tracer may take the signal away. The call
then goes back to user mode with an error that only a tracer sees (512, 514, or 516, which `strace` writes as
`ERESTARTSYS`, `ERESTARTNOHAND`, and `ERESTART_RESTARTBLOCK`). It is made once more, or fails with EINTR, when the
signal is settled. A wait with a time limit keeps the time at which it ends.

## Cost

A thread without a tracer pays nothing of its own: system call entry tests the same word as for
[seccomp](seccomp.md), and the return the word that it tests for signals. `bbench getpid` in two guests on one ARM64
machine, one with main's kernel and one with this, called in turn: 100 pairs of 2,000,000 calls gave a median ratio of 1.006 and
100 more 1.018, both within the spread of the pairs (quartiles 0.991 to 1.024, and 1.005 to 1.032). x86-64 is
not measured. While no thread at all is traced, a wait and an exit look for none (`ptrace::any`).

## Differences from Linux

- A thread that waits for a tracee, and for nothing else, fails with ECHILD when another thread of the tracer lets that tracee
  go or ends, and when the tracee executes a program and loses the number that the thread waits for. Linux leaves it asleep.
- `PTRACE_POKEDATA` and `process_vm_writev` fail with EIO and EFAULT for a page that the tracee may not write. On Linux
  `PTRACE_POKEDATA` writes there, for breakpoints.
- An unprivileged tracer that attaches while the same user's process is in the last steps of the exec of a set-user-ID program
  makes that exec fail. The process ends, and gives its tracer nothing.
- Registers that the tracer sets at the event of a vfork or an exit have no effect.
- On x86-64, registers with an instruction or stack pointer outside user space are refused with EIO.
- There is no `/proc/<pid>/syscall`. `strace -p` on a process that waits in a call says that the call goes on, and not which it is.

## Sources

- ptrace(2), with its section "Ptrace access mode checking", wait(2), process_vm_readv(2), seccomp(2), execve(2),
  restart_syscall(2), signal(7), and PR_SET_DUMPABLE(2const).
- The rust-lang libc crate (0.2.192) for the numbers and structures.
- Black-box runs on Linux 7.0 (arm64) of `userspace/programs/src/ptrace_cases.rs`, for what the pages leave open: the order
  of stops, what `siginfo_t` holds at each, the errors, and how a wait goes on after a stop.

## Tests

- `tools/process-needs-host-tests` (`kernel/src/process/ptrace.rs`): who may trace whom, and the states of a stop.
- `tests/child_wait_host.py`: the end of a trace and of a traced child, for the threads of its tracer and for its parent, and that
  nothing but `end_trace` ends one.
- `tests/process_group_host.py`: the exec of a set-user-ID program under a tracer, and credentials.
- `tools/signal-host-tests`: signals that a tracer sees first, and waits that are made once more.
- The users suite's `ptrace` cases (`--case ptrace`) print the text that the same program printed on Linux, but for the first of the
  differences above.
- `strace`'s own suite in Wonderland, run on Breenix (`tools/btest`).
