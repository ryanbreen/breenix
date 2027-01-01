# Namespaces

The kernel starts with one namespace of each of the eight kinds in namespaces(7): the initial cgroup, IPC, mount,
network, PID, time, user, and UTS namespaces. Any user can make a user namespace, and whoever has CAP_SYS_ADMIN in a
user namespace can give a process there an IPC, a mount, a PID, or a UTS namespace of its own. The cgroup, network, and
time kinds have the initial namespace alone.

| Interface | State | What a caller gets |
|---|---|---|
| `/proc/<pid>/ns/` | Real | Ten links: `cgroup`, `ipc`, `mnt`, `net`, `pid`, `pid_for_children`, `time`, `time_for_children`, `user`, and `uts` |
| `NS_GET_NSTYPE`, `NS_GET_USERNS`, `NS_GET_PARENT`, `NS_GET_OWNER_UID` | Real | Below |
| `NS_GET_PID_FROM_PIDNS`, `NS_GET_TGID_FROM_PIDNS`, `NS_GET_PID_IN_PIDNS`, and `NS_GET_TGID_IN_PIDNS` | Real | A number of one PID namespace in another |
| Other nsfs requests (`NS_GET_MNTNS_ID` and `NS_MNT_*`) | Not supported | ENOTTY |
| unshare(2), and clone(2)'s and clone3(2)'s `CLONE_NEWUSER`, `CLONE_NEWPID`, `CLONE_NEWNS`, `CLONE_NEWUTS`, and `CLONE_NEWIPC` | Real | A new namespace |
| Their `CLONE_NEWCGROUP`, `CLONE_NEWNET`, and `CLONE_NEWTIME` | Not supported | EINVAL, as from a kernel built without them |
| `/proc/<pid>/uid_map`, `gid_map`, `projid_map`, and `setgroups` | Real | Below |
| `/proc/sys/user/max_*_namespaces` | Real | The limits of the caller's user namespace |
| `/proc/sys/kernel/ns_last_pid` | Real | The number given last in the caller's PID namespace |
| setns(2) by namespace file or pidfd | Real | Below |
| A bind mount of a namespace file | Real | The mount keeps the namespace |
| A bind mount of one file, and of `/dev`, `/proc`, `/sys`, or an entry inside them, read-only or not | Real | Below |
| pivot_root(2) | Real, in a created mount namespace | EINVAL in the initial one |
| `/proc/<pid>/mounts`, `mountinfo`, `root`, and `cwd` | Real | Those of the process's mount namespace |

## Sources

- user_namespaces(7), pid_namespaces(7), credentials(7), proc_pid_uid_map(5), proc_pid_setgroups(5), and
  proc_pid_projid_map(5) for the two kinds that divide users and processes.
- namespaces(7) for the links, their text, the inspection rule, and what keeps a namespace; ioctl_ns(2) for the
  requests and their errors; setns(2), unshare(2), clone(2), and pivot_root(2) for the arguments and errors;
  mount_namespaces(7), uts_namespaces(7), and ipc_namespaces(7) for what each kind keeps apart; statfs(2) for
  `NSFS_MAGIC`.
- The rust-lang libc crate (0.2.192) for the `CLONE_NEW*`, `NS_GET_*`, `EUSERS`, and `SYS_setns` numbers.
- The inode numbers are the ones the listing in namespaces(7) shows.
- Where the pages leave a result open, a black-box run on Linux 7.0.14 (aarch64, a privileged container in the
  host's PID, IPC, UTS, network, and cgroup namespaces, 22 December 2026) settled it. Those results are marked
  "observed" below.

## The links

Reading a link gives `type:[inode]`, such as `uts:[4026531838]`. A created namespace has an inode number no other one
had since boot. The two `_for_children` links name the same namespaces as `pid` and `time`. Following a link opens
the namespace itself, a file of mode 0444 owned by root on its own device, whose st_dev and st_ino are the same
through the link of each process in it. statfs(2) reports `NSFS_MAGIC`.

- The directory and the links follow the rule for `/proc/<pid>/fd`: the caller must be root, be the process, or be
  allowed to inspect it (`process::privilege::may_inspect`), or the call fails with EACCES. lstat(2) stays open to
  other users.
- Opening one for writing fails with EPERM, root included, and so does access(2) with `W_OK` (observed).
- read(2) fails with EINVAL, and poll(2) reports the file ready (observed).
- An `O_PATH` descriptor takes neither the ioctls nor setns(2) (EBADF).

## The ioctls

| Request | user | pid | the other six |
|---|---|---|---|
| `NS_GET_NSTYPE` | `CLONE_NEWUSER` | `CLONE_NEWPID` | the kind's `CLONE_NEW*` flag |
| `NS_GET_USERNS` | its parent | the user namespace that owns it | the user namespace that owns it |
| `NS_GET_PARENT` | its parent | its parent | EINVAL |
| `NS_GET_OWNER_UID` | the user that made it, as the caller sees it | EINVAL | EINVAL |

The descriptor that the first two give is read-only and close-on-exec. They are EPERM when the answer is outside the
caller's own namespace of that kind, as it is for the parent of an initial one.

## The rule for rights

**A right is asked for as a capability and the user namespace that owns the object, never as a capability alone.**
Each check of the kernel names an `Over`, and one function, `holds_over` in `kernel/src/process/user_ns.rs`, answers it
as user_namespaces(7) does: a process has a capability over what its own user namespace or one below that owns when it
is in the process's effective set, and every capability over a namespace whose maker it is, seen from the parent. No
capability of a created user namespace counts for what the whole machine shares.

**An ID that crosses from one user namespace into another is translated by one function.** `Map::other` is behind
`UserNs::user`, `group`, `uid`, and `gid`. An ID inside a namespace is a `u32`, and the kernel's own is a `Kuid` or a
`Kgid` (`kernel/src/fs/ids.rs`), which has no arithmetic and no default, so a place that forgets the translation does not
compile. A process reads 65534 for an ID that its namespace has no number for.

A process that never entered a created user namespace is told so by one flag of its account, and pays for nothing
else.

### Who owns what a check is about

| Owner (`Over`) | What is asked for |
|---|---|
| The caller's own user namespace (`Own`) | setuid(2), setgid(2), setgroups(2), and their families (CAP_SETUID and CAP_SETGID, for IDs that have a number there); capset(2), the bounding and ambient sets, and the securebits (CAP_SETPCAP); chroot(2); a seccomp filter without no_new_privs; unshare(2) and clone(2) of the kinds other than user; setns(2), beside the target's owner; `/proc/sys/user` (CAP_SYS_RESOURCE); and another user or group in SCM_CREDENTIALS (CAP_SETUID and CAP_SETGID) |
| The user and the group of a file (`File`): both need a number in the caller's namespace | CAP_CHOWN, CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH, and CAP_FSETID for a change of mode. CAP_FOWNER needs a number for the user alone (`FileOwner`) |
| The owner of a process's user namespace | kill(2) and its relatives (CAP_KILL); inspection and ptrace(2) (CAP_SYS_PTRACE), and over the namespace that its program was started in too; prlimit(2) of another process (CAP_SYS_RESOURCE); and the nice value and the I/O priority of another user's process (CAP_SYS_NICE) |
| The owner of the mount namespace | mount(2), umount2(2), and pivot_root(2) |
| The user namespace of who made a tree of mounts that has no place, or a context of fsopen(2) | mount_setattr(2) and a copy of the tree; FSCONFIG_CMD_CREATE |
| The user namespace of who made a filesystem | A change of its own options (`MS_REMOUNT` without `MS_BIND`, and FSCONFIG_CMD_RECONFIGURE), by whatever mount it is reached. That of a disk, and of `/dev` and `/sys`, is the first one's, and that of a `/proc` is its PID namespace's owner's |
| The owner of the UTS namespace | sethostname(2), setdomainname(2), and `/proc/sys/kernel/hostname` and `domainname` |
| The owner of the IPC namespace | System V objects past their mode, their change, and their removal (CAP_IPC_OWNER and CAP_SYS_ADMIN) |
| The owner of the PID namespace | set_tid in clone3(2), and `/proc/sys/kernel/ns_last_pid`; reboot(2) in a created one, which ends it; a mount of its `/proc`; and another process in SCM_CREDENTIALS |
| The user namespace that is entered or mapped | setns(2) into it, the two maps, `projid_map`, and `setgroups` |
| **The first user namespace (`First`): what stays the machine's** | reboot(2) and the setting for Ctrl-Alt-Del; the clocks, clock_adjtime(2), the hardware clock, and alarm timers (CAP_SYS_TIME and CAP_WAKE_ALARM); swap; acct(2); mount(2) of a disk or a `ufs`, a remount or freeze of a disk's file system, quotas and reserved blocks, FIBMAP, loop devices, and raw disks; device nodes; the immutable and append-only flags, `trusted.*` and `security.*` attributes, and the set-ID bits that a write keeps; every setting below `/proc/sys` that is not named above; the kernel's log, traces, and reports; raising a hard limit, the user's limits (processes, queues, pipes, locked and huge pages), and the floor of oom_score_adj; real-time policies, negative nice values, and the real-time I/O class; interfaces, routes, ports below 1024, raw and packet sockets, SO_MARK, and SO_BINDTODEVICE, since the network is not divided; the seat, displays, windows, virtual terminals, taking or revoking a terminal, and the login tag; and the kernel's test controls |

Two checks ask for the kernel's user 0 itself: a local socket that takes connections from root alone, and the owner of
the file that orders a power-off. User 0 of a created namespace is neither. `privilege::Operation::owner` is the list for
the operations of the system, and an operation that says nothing there is the first namespace's.

## User namespaces

- **Making one** takes no capability, as root and as an ordinary user. EPERM in a chroot, and for a caller whose effective user or
  group has no number in its own namespace, EINVAL for a process with more than one thread, and ENOSPC for a nesting past 33 levels (observed) or
  past `max_user_namespaces` of any namespace above. The first process inside has every capability there and none
  outside. An exec keeps them only for user 0 of the namespace or through the ambient set, as anywhere.
- **The maps** are written once, at most 340 lines in less than 4096 bytes, by a process in the namespace or its
  parent with CAP_SYS_ADMIN over it. Without CAP_SETUID or CAP_SETGID in the parent a map has one line, for the
  writer's own ID, and for `gid_map` after `setgroups` says `deny`. The opener of the file and the writer both have to
  have the right. A map of the parent's user 0 also needs CAP_SETFCAP.
- **IDs** are translated in stat(2), chown(2), the setuid(2) family, access(2), ACLs, the options of a tmpfs, SO_PEERCRED, SCM_CREDENTIALS,
  si_uid, System V objects, message queues, `/proc`, and `/proc/net`. chown(2) and the setuid(2) family are EINVAL for a number
  that the map has none for.
- **A set-user-ID or set-group-ID program** gives its identity only when both its user and its group have a number in the
  caller's namespace. The capabilities of a file count there when they are for
  each namespace, or for this one or one above it (capabilities(7), "Namespaced file capabilities"). What user 0 of a
  created namespace sets on a file that it owns is for that namespace, and another reads it with EOVERFLOW.
- **The limit of processes** (RLIMIT_NPROC) counts a user's processes in each user namespace for itself. Everything in a created one
  also counts above it for the user who made it, against the limit that the maker had then (observed).
- **Mounts.** With a mount namespace that a created user namespace owns, a tmpfs, a bind, and, for the owner of the PID
  namespace, a `proc` can be mounted. The mounts that came with it cannot be unmounted, moved, or uncovered one by one, and keep the flags they
  had. A disk cannot be mounted. Where the only `/proc` that is seen was left read-only, a new one is read-only too, and
  stays so.
- **What is given by a descriptor** belongs to who made it, and not to who has it. Of a tree that open_tree(2) or fsmount(2)
  made in a more privileged user namespace a process can read and write the files, and it can give the tree a place. There the tree
  has what the mounts that come with a new namespace have: its flags stay, its mounts stay together, and a shared one is a slave. The
  filesystem that a context makes has the IDs, and a `/proc` the processes, of who opened the context.

## PID namespaces

- unshare(2) and setns(2) change the namespace of the caller's later children, and clone(2) starts the child in it. A process has a
  number in its own namespace and in each one above, up to 32 below the first.
- **The first process** has number 1. A signal without a handler does nothing to it when a process of its own namespace sends it,
  SIGKILL and SIGSTOP included, and those two work from above. It adopts the orphans of its namespace. When it ends, each other process there is killed, and a
  fork into the namespace is ENOMEM. It can be waited for, and its pidfd is readable, only when none of
  them is left, not even an ended one that a parent outside or a tracer has yet to wait for (observed).
- **Each call gives the number that its caller sees**: getpid(2), getppid(2), gettid(2), wait4(2), waitid(2), kill(2), ptrace(2), F_GETLK, F_GETOWN,
  tcgetpgrp(3), SO_PEERCRED, SCM_CREDENTIALS, si_pid, futex words of a priority-inheritance lock, System V `lpid`, and `/proc/locks`. A process
  that the caller's namespace does not show is 0, and naming one is ESRCH.
- **A process group is one group, wherever its members are.** kill(2) of 0 or of a group, the group's nice value and I/O priority, and the
  SIGIO of a group that owns a descriptor also reach a member that began outside, which the caller has no number for (observed). kill(2) of -1 and
  a user's nice values and I/O priorities reach only the processes that the caller's namespace shows. kill(2) of -1 leaves out the caller, and
  is 0 where there are others and it may signal none of them (observed). tcsetpgrp(3) of a number that nothing there has is ESRCH.
- **A message keeps its sender's numbers.** SCM_CREDENTIALS and SO_PEERCRED tell the number that the sender had, also after it has ended and
  another process has it.
- `NSpid`, `NStgid`, `NSpgid`, and `NSsid` in `/proc/<pid>/status` have the numbers from the reader's namespace down. A mount of `proc`
  shows the namespace of whoever mounted it, and `/proc/self` there is absent for a process that it does not show.
- clone3(2)'s `set_tid` takes a number for each level, and a write to `ns_last_pid` says which one comes next.
- reboot(2) in a created namespace ends its first process, with SIGHUP for a restart and SIGINT for a halt.

What the kernel shows of its own, such as a window's process, the trace, and the inode numbers of `/proc`, has the kernel's own numbers.

## Making a namespace

unshare(2) moves the calling thread into new namespaces, and clone(2) starts its child in them. For every kind but
the user one the caller needs CAP_SYS_ADMIN (EPERM), which a user namespace that is asked for in the same call gives. An
unsupported kind is EINVAL before that. A refusal changes nothing.

- **Mount.** The new namespace starts with a copy of each mount, with an ID and flags of its own, that shows the same
  filesystem. The caller's root and working directories move to the copies. A mount that is private, as each is that
  nobody has changed, has nothing to do with its copy: no mount or unmount on one side is seen on the other. That of a
  shared one is its peer. In a mount namespace of another user namespace it is a slave. `CLONE_NEWNS` implies `CLONE_FS` in unshare, and with `CLONE_FS` it is
  EINVAL in clone.
- **UTS.** The host and domain names start as a copy.
- **IPC.** The System V queues, sets, and segments and the POSIX queue names start empty. `CLONE_NEWIPC` implies
  `CLONE_SYSVSEM` in unshare: the caller first leaves its SEM_UNDO list, as setns into an IPC namespace does. With
  `CLONE_SYSVSEM` it is EINVAL in clone. A segment that is attached stays attached. setns(2), the links, and the
  ioctls take an IPC namespace as they do the others.
- unshare also takes `CLONE_FS`, `CLONE_FILES`, and `CLONE_SYSVSEM` alone, and from a process with one thread
  `CLONE_VM`, `CLONE_SIGHAND`, and `CLONE_THREAD`, which change nothing there.

mount(2) takes `MS_SHARED`, `MS_PRIVATE`, `MS_SLAVE`, and `MS_UNBINDABLE`, with or without `MS_REC`, on any mount, and
`/proc/<pid>/mountinfo` shows the type: `shared:N` and `master:N` with the number of the peer group, and `unbindable`. An
unbindable mount is EINVAL to bind and is left out of a recursive bind. What is mounted on a shared mount is shared, a
mount on a shared one cannot be moved, and pivot_root(2) refuses a shared parent.

**Mounts spread as mount_namespaces(7) says.** What is mounted on a shared mount, moved there, or unmounted from it
appears on its peers and their slaves, and goes there, in each namespace. A bind shows a part of the filesystem, and gets
only what is mounted in that part. Every mount here is private until somebody makes it shared, and the system's own
programs share none. When a mount is detached with what is below it, a mount that somebody put on one of the copies goes up
to where the first of those was.

**The most mounts** of a namespace are in `/proc/sys/fs/mount-max`, which root can set: 16,384, where Linux has 100,000. Every call
that would make more, what spreads to others included, is ENOSPC and makes none. A new namespace's copy and a move are not
asked, and a tree without a place counts when it gets one.

**Mounts by descriptor.** fsopen(2), fspick(2), fsconfig(2), and fsmount(2) make and change a filesystem, open_tree(2)
copies a mount or a tree of them, move_mount(2) gives one its place, and mount_setattr(2) changes the flags and the type of
one mount or, all or nothing, of a whole tree. A mount without a place goes with its last descriptor and the files that
are open on it. What they do not have, each EINVAL: ID-mapped mounts, `MOUNT_ATTR_NOSYMFOLLOW`, `MOUNT_ATTR_STRICTATIME`,
`MOVE_MOUNT_SET_GROUP`, and `MOVE_MOUNT_BENEATH`. Five more differ from Linux:

- The descriptor of fsopen and of fspick has no messages to read (ENODATA).
- After FSCONFIG_CMD_RECONFIGURE the filesystem is still read-only or not as it was told, for the next one. Linux forgets it.
- Once the mount that fspick was given is unmounted, FSCONFIG_CMD_RECONFIGURE is EINVAL.
- The options of one context are at most a page in all (EINVAL), as those of mount(2) are.
- Linux lets whoever has the descriptor of a tree change its flags, unmount what is in it, and share mounts with who made it.
  Here that takes rights over its maker's user namespace (EPERM for the flags).

`MS_NOATIME` and `MS_NODIRATIME`, and the attributes of the same names, are flags of one mount, on every filesystem.
A remount that says nothing of access times leaves them as they are.

## Mounts of another namespace

A call changes only the caller's own mount namespace. A mount of another one, reached through a descriptor or
`/proc/<pid>/root`, can be walked, read, and written, and is EINVAL to mount(2), umount2(2), and pivot_root(2). A
filesystem stops when no namespace shows it. rmdir(2) of a directory that is a mount point in any namespace is EBUSY,
where Linux detaches the other namespace's mount.

Every mount of one filesystem has the same `f_fsid` in statfs(2) and fstatfs(2). A descriptor of a directory on a
daemon's filesystem goes on in the caller's own mount of it once the mount it was opened through has gone.

`/proc/<pid>/root` and `/proc/<pid>/cwd` lead to the directory itself. A caller that has called chroot(2) cannot use
them, or a descriptor's link followed by more of a pathname, to leave its root: ENOENT, where Linux lets a caller that
may inspect the process through. A program run through a mount of another namespace gets no identity from its set-ID
bits, as on a `nosuid` mount.

A mount of `proc`, or a bind of `/dev`, `/dev/pts`, `/proc`, or `/sys`, is where it is mounted: getcwd(2) and `..` follow the names
there, and `/dev/fd` and the like start from the caller's root, so a new root needs its own `proc` for them.

pivot_root(2) follows its page. `/` is the namespace's root for each process that has not called chroot(2), so those
processes move to the new root. `pivot_root . .` stacks the old root on the new one, where `umount2(".",
MNT_DETACH)` takes it off.

## The end of a namespace

A created namespace lives while a process, an open namespace file, or a bind mount of one holds it. Dropping the last
reference can happen anywhere, also with a kernel lock held, so it only queues what the namespace leaves. The kernel
thread `namespaces` then takes its mounts away as `MNT_DETACH` does and frees its IPC objects. That is a moment
after the last holder's exit or close, not a part of it. A mount that somebody outside still uses (an open file that
was passed on, for example) ends with that user, and a filesystem ends with its last mount in any namespace, with
everything written first. Each filesystem ends in a thread of its own, so a disk that waits holds up no other.

A mount namespace's file can be bound only in an older mount namespace (EINVAL otherwise), and a copy leaves out the
binds of mount namespaces, so none can hold itself (mount_namespaces(7)).

## setns

With a namespace file, `nstype` is 0 or that kind's flag. With a pidfd, it is a set of one or more flags. Any other
descriptor or value is EINVAL. The checks run in this order (observed):

1. A pidfd's process must be one the caller may inspect (EPERM) that has not ended (ESRCH).
2. The caller's own user namespace cannot be joined again (EINVAL), even by root, and no user namespace by a process
   that has several threads or shares its directories.
3. A process with more than one thread cannot join a time namespace (EUSERS).
4. The caller needs `CAP_SYS_ADMIN` over the target's owner and in its own user namespace (EPERM), and for a mount
   namespace `CAP_SYS_CHROOT` too. A user namespace that is joined in the same call comes first, and gives both.
5. A caller that shares its root and working directory with another thread or process (`CLONE_FS`) cannot join a
   mount namespace (EINVAL).
6. A PID namespace has to be the caller's own or one below it (EINVAL).

With several flags, checks 2 to 6 run for one kind at a time, in the order user, mnt, uts, ipc, pid, cgroup, net, and
time, and the first refusal is the result. So a threaded process that is not root gets EPERM for uts and time
together, but EUSERS for time alone.

A pidfd with several flags joins either each kind or no kind. Joining the mount namespace makes its `/` the
caller's root and working directory (observed), so a root process inside a chroot leaves it that way. Root in a
chroot is not confined on Breenix, as on Linux (chroot(2)), and nobody can make a user namespace there.

**One difference from Linux 7.0.** There, a pidfd join of the mount namespace together with a second kind passed
while `CLONE_FS` was shared. setns(2) says it fails, and passing would move the sharer's root too, so Breenix
returns EINVAL.

**Binds of files and of entries of `/dev`, `/proc`, and `/sys`.** A file is bound onto a file, and a directory onto a
directory. `MS_REMOUNT | MS_BIND | MS_RDONLY` makes that one mount read-only: what would change something there is EROFS,
while a device of a read-only `/dev` is still written. It is EBUSY while a
file of the mount is open for writing. `/proc/sys` can so be read-only in a `/proc` that is not. What comes and goes
has no lasting place to bind, and is EINVAL: the directories of processes in `/proc`, what is inside `/dev/fd`, `/dev/mqueue`,
`/dev/pts`, `/dev/shm`, and `/proc/net/bonding`, and the directories of network interfaces in `/sys`. At most 512
different entries can be bound until the next restart, and one more is ENOSPC.

**Other differences.** A bind with `MS_REC` over a `ufs` mount is EINVAL. Another mount goes on top of
one that is there, as on Linux, but EBUSY for a disk, and on a `ufs` mount. A path of more than 4,095 bytes is
`(unreachable)/` and the last name in `mountinfo` and `/proc/<pid>/maps`, where Linux shows it whole. `/dev/mqueue` lists the queues of the caller's IPC namespace, where Linux lists those of the namespace that
mounted it. A signal's `si_uid` is the true user of the sender by the receiver's namespace, where Linux 7.0 gives
the number that the sender's own namespace has. Following `/proc/<pid>/exe` is ENOENT for a process in another mount namespace, and for a program outside
the caller's root. The per-user limit on message queue bytes counts a user's queues in every IPC namespace.

## Where it lives

`kernel/src/process/user_ns.rs` has the rule for rights, the maps, and the types' translation, and
`kernel/src/process/pid_ns.rs` the numbers of a PID namespace and `Named`, by which something is kept of a process that can end. `kernel/src/process/ns_limits.rs` counts for the limits.
`kernel/src/process/namespace.rs` has the kinds and links, and `kernel/src/process/namespaces.rs` a process's own
namespaces, their making, and their end. `kernel/src/syscall/namespace_rules.rs` has the rules for flags and refusals,
and `kernel/src/syscall/namespace.rs` the file and the calls. A mount's namespace is a number on its entry in
`kernel/src/fs/vfs/mount_table.rs`, 0 for the initial one, and a pathname walk copies its own namespace's entries as
it did before there were others: `Credentials::space` is read with the identity, and there is no lock for it. The IPC
tables are in `kernel/src/ipc/namespace.rs`, and the names in `kernel/src/fs/procfs/sysctl.rs`. Until the first
namespace is made, uname(2) and the IPC calls look nothing up.

The rules have host tests in `tools/process-needs-host-tests`, and the mount table, the walk, and the binds of
namespace files in `tools/vfs-host-tests`. The guest cases are the users suite's `ns-links`, `ns-ioctls`, `ns-setns`,
`ns-setns-caller`, `ns-unshare`, `ns-uts`, `ns-ipc`, `ns-mounts`, `ns-pivot-root`, `ns-lifetime`, `ns-users`, and `ns-processes`, selected
together as `--suite users --case namespace-needs`, which also runs `proc-dev/mount-calls` (mounts by descriptor),
`proc-dev/mount-handed` (a descriptor that another user namespace is given), and `proc-dev/mount-spread` (what is mounted on a shared
mount).
