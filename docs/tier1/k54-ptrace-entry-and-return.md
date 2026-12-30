# K54: ptrace at system call entry and return

ptrace needs three things of the code that each system call passes through, in `kernel/src/syscall/handler.rs` (x86-64)
and `kernel/src/arch_impl/aarch64/syscall_entry.rs` (ARM64).

| Place | What changed | Why there |
|---|---|---|
| Entry | The word that [seccomp's hook](k51-seccomp-entry-hook.md) tests (`EntryHook`) has a second bit, set while a tracer watches the thread's calls. The cold function behind it, `refused_at_entry` or `admitted_at_entry`, shows the call to the tracer and then asks the filters. | A tracer sees each call before it runs and may change it, whichever instruction made it. |
| Return | The check of what a thread owes before user mode returns at once, as before, when there is nothing. The loop behind it, now a cold function (`work_before_ring3`, `work_before_el0`), also reports the thread's stops. | The end of a call, an event inside it, and a signal are reported when the call is over and before user mode runs. The thread's "look again" word, which signals set already, says so. |
| exit and exit_group | A thread that is traced reports its exit first. | The tracer reads its registers and memory while it still has them. |

## Breakpoints and steps

| Place | What changed | Why there |
|---|---|---|
| Entry | The same word has a third bit, set while a tracer steps the thread. | The processor does not trap at the end of a system call, so the kernel ends the step there. |
| Return | The loop behind the check gets the frame when nothing more is owed, and sets the trap after one instruction in it. | A step begins with the registers that the thread goes on with. |
| A switch on ARM64 | `fpsimd::load_incoming` tests one word of the incoming thread, and loads its debug registers when that is set. | Each CPU has them for whichever thread it runs. |
| A switch on x86-64 | `fpu::hand_over_with` tests, in one branch, a word of the CPU's and one of the incoming thread, and writes the debug registers when either is set. | As on ARM64, but a thread that has some also gives them up as it leaves. |
| `#DB` on x86-64 | It runs on a stack of its own (IST), one on each CPU. | It may arrive at the kernel's first instruction, on the user's stack ([ptrace](../users/ptrace.md#breakpoints-and-steps)). |
| `#DB` and `#BP` on x86-64 (`interrupts.rs`) | They note the end of a step, or the SIGTRAP that is due, and ask for the return path that signals take. They log nothing now. | They run in the thread's own context, and neither may take the process manager's lock. |

## Cost on the path

Entry has no new test, and a switch one test. The return has none either, and the check no longer saves the registers that only its loop
uses. There is no logging, lock, allocation, formatting, page-table work, or I/O on the path of a thread that nobody traces.
[ptrace](../users/ptrace.md#cost) has the numbers for both architectures.

## Boot evidence

An ARM64 guest ran the users suite's `ptrace` cases, `strace`'s own suite, and `enosys`'s, with `strace` used by hand. The numbers are in the
pull request. An x86-64 server ran the same `ptrace` cases, the suites
`memory` and `threads`, and the namespace cases, and gdb with breakpoints, steps, and watched addresses.
