# ptrace

One process, the tracer, can watch and steer the threads of another: it sees each system call and each signal, reads and
writes memory and registers, and says when a thread goes on. `strace` and `gdb` are built on it.

## State

| Interface | State | What a caller gets |
|-----------|-------|--------------------|
| `PTRACE_TRACEME`, `_ATTACH`, `_SEIZE`, `_INTERRUPT`, `_LISTEN`, `_CONT`, `_SYSCALL`, `_SINGLESTEP`, `_KILL`, `_DETACH` | Real | See below |
| `PTRACE_SETOPTIONS` with `TRACESYSGOOD`, `EXITKILL`, and the events for fork, vfork, clone, exec, the end of a vfork, exit, and seccomp | Real | The events |
| `PTRACE_GET_SYSCALL_INFO`, `_GETSIGINFO`, `_SETSIGINFO`, `_GETEVENTMSG`, `_GETSIGMASK`, `_SETSIGMASK` | Real | |
| `PTRACE_GETREGSET`, `_SETREGSET` with `NT_PRSTATUS`, and `NT_ARM_SYSTEM_CALL` on ARM64 | Real | The general registers, and the number of the call |
| `PTRACE_GETREGS`, `_SETREGS` | Real on x86-64 | The same registers. ARM64 has neither request, as on Linux |
| The same with `NT_PRFPREG`, and `NT_ARM_TLS` on ARM64; `PTRACE_GETFPREGS`, `_SETFPREGS`, `_PEEKUSER`, and `_POKEUSER` on x86-64 | Real | The registers for floating point, the thread pointer, and `struct user` |
| `NT_ARM_HW_BREAK` and `NT_ARM_HW_WATCH` on ARM64, and `u_debugreg` on x86-64 | Real, on x86-64 for stores and code | [Watched addresses](#breakpoints-and-steps) |
| `PTRACE_PEEKDATA`, `_PEEKTEXT`, `_POKEDATA`, `_POKETEXT`, `/proc/<pid>/mem`, `process_vm_readv(2)`, `process_vm_writev(2)` | Real | [Memory](#the-memory-of-a-tracee) |
| `__WALL`, `__WCLONE`, `__WNOTHREAD` of `wait4(2)` and `waitid(2)` | Real | Stops of traced threads, beside the caller's own children |
| `TracerPid` and the state `t` in `/proc/<pid>/status`, and `t` in `/proc/<pid>/stat` | Real | |
| Other register sets, such as `NT_X86_XSTATE`, `NT_ARM_SVE`, and `NT_ARM_PAC_MASK`, and other requests | Not there | EINVAL for a register set, and EIO for a request |
| `PTRACE_O_SUSPEND_SECCOMP` | Not there | EINVAL |

`kernel/src/process/ptrace.rs` holds what a traced thread's row knows and the rules of its stops, without a lock, so that
host tests can drive them. `kernel/src/syscall/ptrace.rs` has the requests and the stop itself, and
`kernel/src/memory/foreign.rs` reads and writes another process's memory, for `kernel/src/fs/procfs/memory.rs` too.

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

The signal of an end, SIGCHLD to the parent or to a tracer, is queued in the hold of the process manager's lock that shows the end
to a wait and to a pidfd. Whoever sees the end finds the signal. Only the wake comes later (`signal_end`, `signal_tracer`).

A `PIDFD_THREAD` descriptor of a process's first thread is the process's: it does not tell of the end of that thread alone, and it goes
on with the new program when another thread executes one. A descriptor of another thread is hung up from the
moment at which that thread executes a program and takes the first one's number.

## The memory of a tracee

`/proc/<pid>/mem` opens for whoever may trace the process (`PTRACE_MODE_ATTACH_FSCREDS`), and for the process itself. The question is
asked at the open and holds from then on. The open file keeps the address space that the process had: once
that has executed a program or ended, it reads and writes nothing (0 bytes), and never the new program.

A debugger writes breakpoints into code, which the program itself cannot write. So `PTRACE_POKETEXT`, `PTRACE_POKEDATA`, and
`/proc/<pid>/mem` ask for `Access::Any`, and `process_vm_writev` does not:

| Page | What such a write does |
|---|---|
| Private, whatever its protection | It goes to a copy that is this process's alone, with the protection as it was (`ProcessPageTable::own_page`). The file, the page cache, and each other process with that page keep theirs. A child of a later fork has the copy, as it has the rest of the memory. |
| Shared, and the program may write it | It goes to the page that all share, as a store of the program's would. |
| Shared, and read only for the program | EIO, however the file was opened |

The instruction caches of all processors are made coherent before the writer goes on (`memory/foreign.rs`), and the tracee is in a stop until
after that.

## Breakpoints and steps

- **A breakpoint** is an instruction that the tracer writes: `brk` or `int3`. It gives SIGTRAP: on ARM64 with si_code 1, the
  address of the instruction, and the program counter still there, and on x86-64 with si_code 128, no address, and the program counter
  behind the instruction.
- **`PTRACE_SINGLESTEP`** lets the thread run one instruction. The processor does that, by MDSCR_EL1.SS on ARM64 and the
  trap flag on x86-64. A step ends after a system call, too, which the kernel sees to, since the processor would go on
  into the next instruction, and it ends at the first instruction of a signal's handler. The next stop, whichever it is, ends the step. It is state of the row's
  trace: no child, no other thread, and no later tracer has it, and nothing stays when the trace ends. The trap flag is taken
  out of the registers before a tracer, a handler, or a child sees them.
- **Watched addresses on ARM64** are the processor's own, up to 16 for code and 16 for data. The CPU that is to run the thread loads them
  (`arch_impl/aarch64/debug.rs`). A thread without any costs one load at a switch, and takes nothing back that the
  thread before it left: a trap that is not its own does that.
- **Watched addresses on x86-64** are kept, and not loaded into the processor: the thread runs one instruction at a time, and what it may
  have changed is looked at after each (`ptrace::watch`). A program that is watched is therefore slow. gdb
  needs them for `watch`: it does not fall back to steps of its own when they are refused.

## Cost

A thread without a tracer pays nothing of its own: system call entry tests the same word as for
[seccomp](seccomp.md), and the return the word that it tests for signals. `bbench getpid` in two guests on one ARM64
machine, one with main's kernel and one with this, called in turn: 100 pairs of 2,000,000 calls gave a median ratio of 1.006 and
100 more 1.018, both within the spread of the pairs (quartiles 0.991 to 1.024, and 1.005 to 1.032). x86-64 is
not measured. While no thread at all is traced, a wait and an exit look for none (`ptrace::any`).

## Differences from Linux

- A thread that waits for a tracee, and for nothing else, fails with ECHILD when another thread of the tracer lets that tracee
  go or ends, and when the tracee executes a program and loses the number that the thread waits for. Linux leaves it asleep.
- A program goes on without a step once its tracer has ended, and without the addresses that were watched once it was let go. Linux
  leaves a step there when the tracer ends, and on ARM64 the addresses at a detach, and the program dies of SIGTRAP.
- On x86-64 an address is watched for stores that change it. A load cannot be watched (EINVAL), so `rwatch` and `awatch` fail in gdb, and a
  store of the value that was there already is not told. A child shows no watched addresses, and on Linux those of its parent, which do
  not stop it.
- On x86-64 there is no `NT_X86_XSTATE`, so gdb shows the SSE registers and not the upper halves of AVX's.
- A tracer cannot read a shared memory segment (shmat(2)) that the program made inaccessible.
- `/proc/<pid>/mem` cannot be opened once more through `/proc/self/fd` (ENXIO).
- An unprivileged tracer that attaches while the same user's process is in the last steps of the exec of a set-user-ID program
  makes that exec fail. The process ends, and gives its tracer nothing.
- Registers that the tracer sets at the event of a vfork or an exit have no effect.
- On x86-64, registers with an instruction or stack pointer outside user space are refused with EIO.
- There is no `/proc/<pid>/syscall`. `strace -p` on a process that waits in a call says that the call goes on, and not which it is.

## Sources

- ptrace(2), with its section "Ptrace access mode checking", proc_pid_mem(5), pidfd_open(2), sigaction(2), wait(2), process_vm_readv(2), seccomp(2), execve(2),
  restart_syscall(2), signal(7), and PR_SET_DUMPABLE(2const).
- The rust-lang libc crate (0.2.192) for the numbers and structures.
- Black-box runs on Linux 7.0 (arm64) of `userspace/programs/src/ptrace_cases.rs`, for what the pages leave open: the order
  of stops, what `siginfo_t` holds at each, the errors, and how a wait goes on after a stop. The same for `debug_cases.rs`, on
  Linux 6.8 (x86-64) as well.
- Arm's register descriptions (DDI 0601) for the debug registers.
- Debian's gdb, run on small programs of ours on Debian 13 and on Breenix, side by side.

## Tests

- `tools/process-needs-host-tests` (`kernel/src/process/ptrace.rs`): who may trace whom, and the states of a stop.
- `tests/child_wait_host.py`: the end of a trace and of a traced child, for the threads of its tracer and for its parent, and that
  nothing but `end_trace` ends one.
- `tests/process_group_host.py`: the exec of a set-user-ID program under a tracer, and credentials.
- `tools/signal-host-tests`: signals that a tracer sees first, and waits that are made once more.
- The users suite's cases of `--case ptrace` print the text that the same program printed on Linux, but for the
  first three of the differences above. Two of them compare with what Linux printed on arm64 on both machines: the
  x86-64 one that was asked refuses a `/proc/<pid>/mem` by a policy of its own, and is older than `PIDFD_THREAD`.
- `tests/x86_breakpoint.rs`: the SIGTRAP of an `int3` and of the program's own trap flag.
- `strace`'s own suite in Wonderland, run on Breenix (`tools/btest`).
