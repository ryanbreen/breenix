# no_new_privs and capabilities

A thread has the five capability sets of capabilities(7), and the kernel's checks ask for one capability each
(rulings DEV-640(3)(b) and DEV-664(2) began this with sets that only reported the user ID).

| Interface | What a caller gets |
|-----------|--------------------|
| `capget(2)` | The effective, permitted, and inheritable sets of the caller, another process, or a thread |
| `capset(2)` | The caller's new sets. EPERM for an addition that the rules refuse, and for a target other than the caller |
| `PR_CAPBSET_READ`, `PR_CAPBSET_DROP` | The bounding set. A drop takes CAP_SETPCAP (EPERM), and nothing puts a dropped capability back |
| `PR_CAP_AMBIENT` with `IS_SET`, `RAISE`, `LOWER`, and `CLEAR_ALL` | The ambient set. A raise needs the capability in the permitted and the inheritable set, and `SECBIT_NO_CAP_AMBIENT_RAISE` off (EPERM) |
| `PR_GET_SECUREBITS`, `PR_SET_SECUREBITS` | The four securebits and their locks. A change takes CAP_SETPCAP, and what is locked stays (EPERM) |
| `PR_GET_KEEPCAPS`, `PR_SET_KEEPCAPS` | `SECBIT_KEEP_CAPS`, for any caller, until the next exec |
| `PR_SET_NO_NEW_PRIVS`, `PR_GET_NO_NEW_PRIVS` | An exec by the thread confers no set-ID identity |

A capability past the last one, 40, is EINVAL.

## The model

`kernel/src/process/capability.rs` holds the sets and each rule that changes them, and
`ProcessCredentials::capabilities` keeps them for each thread.

- **The first process** has each capability in its effective, permitted, and bounding sets. fork, clone, and spawn copy
  the parent thread's sets.
- **A change of user ID** follows "Effect of user ID changes on capabilities": the last of the real, effective, and saved
  user IDs to leave 0 empties the permitted, effective, and ambient sets, an effective user ID that leaves 0 empties the
  effective set, and one that becomes 0 fills it from the permitted set. `SECBIT_KEEP_CAPS` and `SECBIT_NO_SETUID_FIXUP`
  change that as the page says. Each thread of the process gets the new IDs and applies the rule to its own sets.
- **An exec** follows "Transformation of capabilities during execve()", with the capabilities of the program's file
  (below). A program that starts with real or effective user ID 0 counts as
  one with each capability, within the bounding set, unless `SECBIT_NOROOT` is on. In a created user namespace that is user
  ID 0 there. The exec of a set-ID program, or of one with capabilities of its own,
  empties the ambient set.
- **Under no_new_privs**, and in an exec that shares its directories with another process, the new permitted set has
  nothing that the caller's lacks. A caller of user ID 0 that gave up a capability does not get it back so.

## The capabilities of a file

The attribute `security.capability` of a program holds them (capabilities(7), "File capabilities"), on BreenFS, ext2, ext3,
ext4, and tmpfs. `kernel/src/fs/vfs/capability.rs` reads it, and where the manual pages leave something open it does what
a Debian 13 guest answered.

- **Set and removed** with CAP_SETFCAP over the file, in version 2 or 3. Another form is EINVAL, version 1 among them.
- **For a user namespace.** What user 0 of a created user namespace sets is for that one and those below it, in version
  3 with that user's ID, and reads there as version 2. In others it gives nothing.
- **At an exec** the program gets what the formula says. A program whose effective bit is set must get each one, or execve(2)
  is EPERM, for root and under no_new_privs too. For root the file's own count for nothing else, unless `SECBIT_NOROOT` is
  on. A program that is set-user-ID root and has its own gives another user those alone.
- **AT_SECURE** is 1 for a user other than 0 when the file's effective bit is set or the program got any, and a process that
  got one that its caller lacked is not dumpable.
- **Ignored** on a mount with `nosuid`, and while a shared writable mapping of the file exists.
- **Taken away**, whoever does it, by a write of a byte or more, a truncation even to the same size, fallocate(2), and
  chown(2) even to the same owner. A shared writable mapping does it too, when it is made, where Linux keeps them: a store
  through a mapping cannot be seen. chmod(2), a rename, a new link, and new times leave them.

A process with user ID 0 and full sets, such as each login of root, may do what it could before. One that gave up a
capability may not do what that capability covers, and a user that kept one may.

`/proc/<pid>/status` shows the sets on its `CapInh`, `CapPrm`, `CapEff`, `CapBnd`, and `CapAmb` lines, and
`/proc/sys/kernel/cap_last_cap` reads 40.

## What the kernel asks for

A check reads the caller's effective set, and asks over the user namespace that owns the object: which one that is for
each check is in [namespaces.md](namespaces.md#who-owns-what-a-check-is-about). Where a document says "root" it means the
capability here, in the first user namespace.

- **Files** (`kernel/src/fs/permissions.rs`): CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH pass the mode bits and
  ACLs, CAP_FOWNER counts as the owner, CAP_CHOWN gives a file away, CAP_FSETID keeps the set-ID bits, and
  CAP_LINUX_IMMUTABLE changes the immutable and append-only flags. access(2) asks with the permitted set of
  real user ID 0, and with none for another user.
- **Processes**: CAP_KILL, CAP_SETUID, CAP_SETGID, CAP_SYS_NICE, and CAP_SYS_RESOURCE. To inspect another process takes the same
  IDs and a permitted set that holds the target's, or CAP_SYS_PTRACE ([ptrace](ptrace.md)).
  Without CAP_SYS_NICE, RLIMIT_RTPRIO and RLIMIT_NICE of the thread that a call is about, and not the caller's,
  say how high its real-time priority and how low its nice value may go. The second is 20 less the limit, both
  limits start at 0, and sched_setattr(2) refuses more with EPERM where setpriority(2) gives EACCES.
- **IPC**: CAP_IPC_OWNER passes the permissions of a System V object, CAP_SYS_ADMIN changes or removes one, and CAP_IPC_LOCK
  locks memory past the limit.
- **Operations of the system** (`Operation::capability` in `kernel/src/process/privilege.rs`): one capability each, such as CAP_NET_ADMIN
  for an interface, CAP_NET_BIND_SERVICE for a port below 1024, CAP_SYS_CHROOT, CAP_SYS_BOOT, and CAP_SYS_TIME. What only
  Breenix has, such as the seat and the trace, takes CAP_SYS_ADMIN.
- **The kernel's log**: CAP_SYSLOG, and CAP_SYS_ADMIN does not do instead. capabilities(7) lists it from the time
  before Linux 2.6.37, when it covered this too. Debian 13 refuses syslog(2) and `/proc/kmsg` to a process with
  CAP_SYS_ADMIN alone.

Two checks are about who the user is, and not about a privilege, so they still compare user ID 0: a local socket that takes
connections from root alone (`SO_BREENIX_ROOT_ONLY`), and the owner of the file that orders a power-off.

## no_new_privs

The attribute is part of a thread's credentials (`ProcessCredentials::no_new_privs`), so each path that carries
credentials carries it:

- **fork, clone, and spawn** copy the parent thread's credentials.
- **exec** keeps it. `ProcessCredentials::after_exec` decides the identity of each exec on both architectures, and
  under no_new_privs it ignores the image's set-user-ID and set-group-ID bits. The program runs with the
  caller's own IDs, and with those of its file's capabilities that the caller has. AT_SECURE is what these give.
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

`pid` in capget is 0 for the caller, or the ID of a process or a thread. Threads and processes share one sequence of
numbers, and the first thread of a process has the process's own. capset acts on the caller alone, so there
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

- `tools/process-needs-host-tests`: `capability_rules.rs` compares each exec, change of user ID, and capset with the formulas of the page for
  every combination of the bits that they read, and checks after random requests that no set gained what the rules do not give. The `k50_*`
  tests hold the layouts, each prctl request, and the production capget and capset where one number is both a
  thread ID and a process ID.
- `kernel/src/process/credentials.rs` and `kernel/src/fs/permissions.rs`: which capability each check asks for, exec under
  no_new_privs, and `adopt`. `tests/process_group_host.py` runs the production commit over two threads.
- The users suite's `proc-dev/no-new-privs`, `proc-dev/nnp-set-id`, `proc-dev/capget`, `proc-dev/cap-refusals`,
  `proc-dev/cap-changes`, and `proc-dev/cap-ambient` cases (`--only cap-needs`).
