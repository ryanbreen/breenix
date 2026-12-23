# Namespaces

Kernel need K48, phases a and b (rulings DEV-640(3), DEV-664(2), and DEV-687(A)). The kernel starts with one
namespace of each of the eight kinds in namespaces(7): the initial cgroup, IPC, mount, network, PID, time, user, and
UTS namespaces. Root can give a process a mount, a UTS, or an IPC namespace of its own, and move processes between
them. The other five kinds have the initial namespace alone; user namespaces are phase c.

| Interface | State | What a caller gets |
|---|---|---|
| `/proc/<pid>/ns/` | Real | Ten links: `cgroup`, `ipc`, `mnt`, `net`, `pid`, `pid_for_children`, `time`, `time_for_children`, `user`, and `uts` |
| `NS_GET_NSTYPE`, `NS_GET_USERNS`, `NS_GET_PARENT`, `NS_GET_OWNER_UID` | Real | Below |
| Other nsfs requests (`NS_GET_MNTNS_ID`, the PID translations, and `NS_MNT_*`) | Not supported | ENOTTY |
| unshare(2), and clone(2)'s `CLONE_NEWNS`, `CLONE_NEWUTS`, and `CLONE_NEWIPC` | Real | A new namespace, for root |
| Their `CLONE_NEWCGROUP`, `CLONE_NEWNET`, `CLONE_NEWPID`, `CLONE_NEWTIME`, and `CLONE_NEWUSER` | Not supported | EINVAL, as from a kernel built without them |
| setns(2) by namespace file or pidfd | Real | Below |
| A bind mount of a namespace file | Real | The mount keeps the namespace |
| pivot_root(2) | Real, in a created mount namespace | EINVAL in the initial one |
| `/proc/<pid>/mounts`, `mountinfo`, `root`, and `cwd` | Real | Those of the process's mount namespace |
| clone3(2) | Not in the kernel, with or without these flags | ENOSYS |

## Sources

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
| `NS_GET_USERNS` | EPERM | a descriptor for the user namespace | a descriptor for the user namespace |
| `NS_GET_PARENT` | EPERM | EPERM | EINVAL |
| `NS_GET_OWNER_UID` | 0 | EINVAL | EINVAL |

The descriptor `NS_GET_USERNS` gives is read-only and close-on-exec. The initial user namespace owns every created
namespace.

## Making a namespace

unshare(2) moves the calling thread into new namespaces, and clone(2) starts its child in them. The effective user ID
must be 0 (EPERM), and an unsupported kind is EINVAL before that. A refusal changes nothing.

- **Mount.** The new namespace starts with a copy of each mount, with an ID and flags of its own, that shows the same
  filesystem. The caller's root and working directories move to the copies. Each mount is private, so no mount or
  unmount on one side is seen on the other. `CLONE_NEWNS` implies `CLONE_FS` in unshare, and with `CLONE_FS` it is
  EINVAL in clone.
- **UTS.** The host and domain names start as a copy.
- **IPC.** The System V queues, sets, and segments and the POSIX queue names start empty. `CLONE_NEWIPC` implies
  `CLONE_SYSVSEM` in unshare: the caller first leaves its SEM_UNDO list, as setns into an IPC namespace does. With
  `CLONE_SYSVSEM` it is EINVAL in clone. A segment that is attached stays attached.
- unshare also takes `CLONE_FS`, `CLONE_FILES`, and `CLONE_SYSVSEM` alone, and from a process with one thread
  `CLONE_VM`, `CLONE_SIGHAND`, and `CLONE_THREAD`, which change nothing there.

mount(2) takes `MS_PRIVATE` and `MS_SLAVE`, with or without `MS_REC`, on any mount: no mount has a peer, so both are
already so. `MS_SHARED` and `MS_UNBINDABLE` are EINVAL.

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

A mount of `proc`, or a bind of `/dev`, `/proc`, or `/sys`, is where it is mounted: getcwd(2) and `..` follow the names
there, and `/dev/fd` and the like start from the caller's root, so a new root needs its own `proc` for them.

pivot_root(2) follows its page. `/` is the namespace's root for each process that has not called chroot(2), so those
processes move to the new root. `pivot_root . .` stacks the old root on the new one, where `umount2(".",
MNT_DETACH)` takes it off.

## The end of a namespace

A created namespace lives while a process, an open namespace file, or a bind mount of one holds it. Dropping the last
reference can happen anywhere, also with a kernel lock held, so it only queues what the namespace leaves. The kernel
thread `namespaces` then unmounts its mounts, each after those on it, and frees its IPC objects. That is a moment
after the last holder's exit or close, not a part of it. A file still open on a filesystem that stops then fails
as after `MNT_FORCE`. A filesystem on a loop device whose own file is in use goes on running without a mount.

A mount namespace's file can be bound only in an older mount namespace (EINVAL otherwise), and a copy leaves out the
binds of mount namespaces, so none can hold itself (mount_namespaces(7)).

## setns

With a namespace file, `nstype` is 0 or that kind's flag. With a pidfd, it is a set of one or more flags. Any other
descriptor or value is EINVAL. The checks run in this order (observed):

1. A pidfd's process must be one the caller may inspect (EPERM) that has not ended (ESRCH).
2. The caller's own user namespace cannot be joined again (EINVAL), even by root.
3. A process with more than one thread cannot join a time namespace (EUSERS).
4. The effective user ID must be 0 (EPERM). This is Breenix's stand-in for `CAP_SYS_ADMIN`, and for
   `CAP_SYS_CHROOT` on the mount namespace.
5. A caller that shares its root and working directory with another thread or process (`CLONE_FS`) cannot join a
   mount namespace (EINVAL).

With several flags, checks 2 to 5 run for one kind at a time, in the order user, mnt, uts, ipc, pid, cgroup, net, and
time, and the first refusal is the result. So a threaded process that is not root gets EPERM for uts and time
together, but EUSERS for time alone.

A pidfd with several flags joins either each kind or no kind. Joining the mount namespace makes its `/` the
caller's root and working directory (observed), so a root process inside a chroot leaves it that way. Root in a
chroot is not confined on Breenix, as on Linux (chroot(2)).

**One difference from Linux 7.0.** There, a pidfd join of the mount namespace together with a second kind passed
while `CLONE_FS` was shared. setns(2) says it fails, and passing would move the sharer's root too, so Breenix
returns EINVAL.

**Other differences.** A bind with `MS_REC` is EINVAL. A second mount on a mount point is EBUSY, except a `proc` on a
`proc`. `/dev/mqueue` lists the queues of the caller's IPC namespace, where Linux lists those of the namespace that
mounted it. Following `/proc/<pid>/exe` is ENOENT for a process in another mount namespace, and for a program outside
the caller's root. The per-user limit on message queue bytes counts a user's queues in every IPC namespace.

## Where it lives

`kernel/src/process/namespace.rs` has the kinds and links, and `kernel/src/process/namespaces.rs` a process's own
namespaces, their making, and their end. `kernel/src/syscall/namespace_rules.rs` has the rules for flags and refusals,
and `kernel/src/syscall/namespace.rs` the file and the calls. A mount's namespace is a number on its entry in
`kernel/src/fs/vfs/mount_table.rs`, 0 for the initial one, and a pathname walk copies its own namespace's entries as
it did before there were others: `Credentials::space` is read with the identity, and there is no lock for it. The IPC
tables are in `kernel/src/ipc/namespace.rs`, and the names in `kernel/src/fs/procfs/sysctl.rs`. Until the first
namespace is made, uname(2) and the IPC calls look nothing up.

The rules have host tests in `tools/process-needs-host-tests`, and the mount table, the walk, and the binds of
namespace files in `tools/vfs-host-tests`. The guest cases are the users suite's `ns-links`, `ns-ioctls`, `ns-setns`,
`ns-setns-caller`, `ns-unshare`, `ns-uts`, `ns-ipc`, `ns-mounts`, `ns-pivot-root`, and `ns-lifetime`, selected
together as `--suite users --case namespace-needs`.
