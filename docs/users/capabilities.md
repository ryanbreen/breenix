# no_new_privs and capabilities

Kernel wave 2b, need K50 (rulings DEV-640(3)(b) and DEV-664(2)).

| Interface | State | What a caller gets |
|-----------|-------|--------------------|
| `prctl(2)` `PR_SET_NO_NEW_PRIVS`, `PR_GET_NO_NEW_PRIVS` | Real | An exec by the thread confers no set-ID identity |
| `capget(2)` | Real | The sets the user IDs give, for the caller or another process |
| `capset(2)` | Stub for a change | Succeeds for the sets the caller has. EPERM for an addition that capset(2) forbids. EINVAL for a change it allows but the user IDs cannot express: a smaller set, a nonempty inheritable set for root, or turning the effective set on without a change of user ID |
| `PR_CAPBSET_READ`, `PR_CAP_AMBIENT_IS_SET`, `PR_GET_SECUREBITS` | Real | 1, 0, and 0 |
| `PR_CAPBSET_DROP` | Stub | EPERM for a capability that exists. EINVAL for root past the last one, so a loop that stops at EINVAL does not take the refusal for the end |
| `PR_SET_SECUREBITS` with a nonzero value | Stub | EINVAL for root, EPERM for a user |
| `PR_CAP_AMBIENT_RAISE` | Refused | EPERM: no capability is inheritable |
| `PR_CAP_AMBIENT_LOWER`, `PR_CAP_AMBIENT_CLEAR_ALL`, `PR_SET_SECUREBITS` 0 | Real | 0: already so. `PR_SET_SECUREBITS` is EPERM for a user |

Other capability requests, such as `PR_SET_KEEPCAPS`, still fail with ENOSYS.

## The model

Privilege is an effective user ID of 0, with no finer split ([the design](design.md), section 2). The capability
interfaces report that model and refuse what it cannot express. A stored partial set would claim a limit
that the kernel does not enforce, so a program that drops one capability from root gets an error and can choose
to give up the user ID instead. `kernel/src/process/capability.rs` holds the rules.

- **Effective** is full (capabilities 0 to 40) at effective user ID 0, and empty otherwise.
- **Permitted** is full while the real, effective, or saved user ID is 0, and empty otherwise. A process with
  saved user ID 0 can take effective user ID 0 again, and capabilities(7) gives the same rule. The wave plan
  said "empty otherwise" for both sets; this is the one difference.
- **Inheritable** and **ambient** are empty.
- **Bounding** is full, because an exec of a set-user-ID-root program gives each privilege. no_new_privs is
  what withholds them.

`/proc/<pid>/status` shows the sets on its `CapInh`, `CapPrm`, `CapEff`, `CapBnd`, and `CapAmb` lines, and
`/proc/sys/kernel/cap_last_cap` reads 40.

## no_new_privs

The attribute is part of a thread's credentials (`ProcessCredentials::no_new_privs`), so each path that carries
credentials carries it:

- **fork, clone, and spawn** copy the parent thread's credentials.
- **exec** keeps it. `ProcessCredentials::after_exec` decides the identity of each exec on both architectures, and
  under no_new_privs it ignores the image's set-user-ID and set-group-ID bits. The program runs with the
  caller's own IDs, and AT_SECURE is what those IDs give.
- **setuid and the other ID calls** change each thread of the process, and leave each thread's own no_new_privs as
  it was (`ProcessCredentials::adopt`).

No call clears it. The value is on the `NoNewPrivs` line of `/proc/<pid>/status`. Under it, `su`, `sudo`, `passwd`, and the
other set-ID programs run without their privilege and so refuse. <!-- claim-lint:ok: userspace/programs/src/suite_cap_needs.rs nnp_set_id runs set-ID copies, root's included, under the attribute -->

## The signal for the end of a parent

`PR_SET_PDEATHSIG` names a signal that the process gets when its parent ends, 0 for none, and `PR_GET_PDEATHSIG` reads
it. A number that is no signal is EINVAL. A fork's child starts without one. An exec keeps it, except the exec of a
set-ID program, and a change of the effective user or group ID clears it.

The parent is the thread that made the child, and not its process: the signal comes when that thread ends, also while
other threads of the process run. One of those is the child's parent then, and its end gives the signal again, as does the
end of a subreaper or init that adopts the child later. PR_SET_PDEATHSIG(2const) says so, and a process on Debian 13 whose
first, second, and third thread ended in turn gave its child three signals. A program that wants the signal
at the end of the whole process makes the child in a thread that stays until then, such as the first.

The signal is the one that the setting names when the parent ends, and it comes as long as any thread of the child runs.
siginfo_t has SI_USER and the process and real user IDs of the parent. Two parents that end close together give two signals.
Without memory to note the second, it still comes, with 0 for both IDs. A chain of processes that ask for SIGKILL ends
one after another.
`kernel/src/process/process.rs` (`ReaperState`) keeps the setting and `kernel/src/syscall/signal.rs`
(`signal_survivors`) sends the signals. `tests/process_group_host.py` and `tests/subreaper_reparent.rs` hold the rules.

## C and Rust

`<sys/prctl.h>` gives these requests their published numbers and passes them `long` arguments. Its earlier
`PR_SET_NO_NEW_PRIVS` and `PR_GET_NO_NEW_PRIVS` were reserved Breenix numbers with no kernel support, and
the kernel uses both for test requests. libbreenix has the same constants in `process`, and `CAPGET` and `CAPSET` in
`syscall::nr`. There are no C wrappers for capget and capset, which capget(2) also says of glibc: use `syscall`.

`pid` in capget is 0 for the caller, or a process ID, or a thread ID that no process has. Breenix numbers threads and
processes apart, so a number can be both; it then means the process, for each caller. A program that asks about
itself passes 0, because its own `gettid` can also be another process's ID. capset acts on the caller alone, so there
0 and the caller's own `gettid` both name the caller, and a target that is not the caller is EPERM.

## Sources

- capget(2), capabilities(7), proc_pid_status(5), proc_sys_kernel(5), setpriv(1), prctl(2), and the 2const pages of the
  requests above.
- The rust-lang libc crate (0.2.192) for the request and system call numbers. It lacks the capability
  numbers; the last one, 40, is an interface fact from the published ABI header linux/capability.h.
- A black-box probe on Linux 7.0.14 (arm64, a container with each capability), written from the pages, for what they leave
  open: a null `datap` succeeds, bits past the last capability are ignored, and extra arguments to
  `PR_CAPBSET_READ` are ignored but those to `PR_CAP_AMBIENT` are EINVAL.

## Tests

- `tools/process-needs-host-tests` (`k50_*`): the sets, capset's refusals, the layouts, each prctl request, and the
  production capget and capset where one number is both a thread ID and a process ID.
- `kernel/src/process/credentials.rs`: exec under no_new_privs, and `adopt`. `tests/process_group_host.py` runs the
  production commit over two threads.
- The users suite's `proc-dev/no-new-privs`, `proc-dev/nnp-set-id`, `proc-dev/capget`, and `proc-dev/cap-refusals`
  cases (`--only cap-needs`).
