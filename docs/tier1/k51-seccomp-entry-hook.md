# K51: the entry hook that runs seccomp filters

Two commits add a feature at system call entry, as ruling DEV-666 allows.

| Commit | Files | Why there |
|---|---|---|
| `79a63230` | `kernel/src/syscall/handler.rs` (x86-64), `kernel/src/arch_impl/aarch64/syscall_entry.rs` (ARM64) | A filter decides whether a call runs, so it has to see each call before the dispatcher does, whichever instruction made it. Entry is the one place the calls pass through. |
| `19dcc606` | the same two | It takes a log flush (x86-64) and a formatted exit record (ARM64) out of the first commit's refusal path. |

## What it does

Each handler tests one word of the calling thread's state (`EntryHook`, through `entry_hooked`) before it reads the
frame. A thread without filters goes on. A thread with one leaves for `refused_at_entry`, a cold function outside the
common path. It opens the kill-custody section a system call runs in, enables interrupts, runs the filters, and for a
refused call runs the return path. ptrace (K54) is to use the same word.

The entry gains no logging, lock, allocation, formatting, page-table work, or I/O. `refused_at_entry` takes the
process manager's lock only to end a thread or a process, as exit does.

## Cost on the path

A thread without filters pays a load of the current thread's pointer, a load of the word, and one branch.

The benchmark's null system call row (`bbench getpid`, 1,000,000 calls in a sample, 21 samples) on the R240, with one
binary for both kernels:

| Kernel | Median | Least | Most |
|---|---|---|---|
| Before: main at `00b82574` | 252.83 ns | 252.49 ns | 253.97 ns |
| After: this change at `32cf0df9` | 255.84 ns | 255.38 ns | 256.54 ns |

The difference is +3.01 ns (+1.19%) on a call. The second kernel also has main's later commits, so it is not the hook's alone.

## Review

The reviews read the hook with the rest of the change. The pull request (#4498) has their findings, and the fixes of the
last round, `19dcc606` among them, had not been reviewed when this was written.

## Boot evidence

The R240 took the kernel of `32cf0df9` as an update in place and ran the five cases:
`SUITE users DONE passed=5 failed=0 skipped=0 total=5 only=seccomp-needs`. The cases enter through `SYSCALL` and `int 0x80`. ARM64's
entry was built, and has not booted with this change.
