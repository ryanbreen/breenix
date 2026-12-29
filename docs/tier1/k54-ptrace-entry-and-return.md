# K54: ptrace at system call entry and return

ptrace needs three things of the code that each system call passes through, in `kernel/src/syscall/handler.rs` (x86-64)
and `kernel/src/arch_impl/aarch64/syscall_entry.rs` (ARM64).

| Place | What changed | Why there |
|---|---|---|
| Entry | The word that [seccomp's hook](k51-seccomp-entry-hook.md) tests (`EntryHook`) has a second bit, set while a tracer watches the thread's calls. The cold function behind it, `refused_at_entry` or `admitted_at_entry`, shows the call to the tracer and then asks the filters. | A tracer sees each call before it runs and may change it, whichever instruction made it. |
| Return | The check of what a thread owes before user mode returns at once, as before, when there is nothing. The loop behind it, now a cold function (`work_before_ring3`, `work_before_el0`), also reports the thread's stops. | The end of a call, an event inside it, and a signal are reported when the call is over and before user mode runs. The thread's "look again" word, which signals set already, says so. |
| exit and exit_group | A thread that is traced reports its exit first. | The tracer reads its registers and memory while it still has them. |

## Cost on the path

Entry has no new test. The return has none either, and the check no longer saves the registers that only its loop
uses. There is no logging, lock, allocation, formatting, page-table work, or I/O on the path of a thread that nobody traces.
[ptrace](../users/ptrace.md#cost) has the numbers for ARM64. x86-64 is not measured.

## Boot evidence

An ARM64 guest ran the users suite's `ptrace` cases, `strace`'s own suite, and `enosys`'s, with `strace` used by hand. The numbers are in the
pull request. x86-64 is built, and has not booted with this change.
