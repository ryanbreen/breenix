# Namespace files and setns

Kernel need K48, phase a (rulings DEV-640(3) and DEV-664(2)). Breenix has one namespace of each of the eight kinds
in namespaces(7): the initial cgroup, IPC, mount, network, PID, time, user, and UTS namespaces. A process is in
those eight from its creation to its end. This phase names them, describes them, and lets root join them. Creating
one (unshare(2), and clone(2)'s `CLONE_NEW*` flags) is phase b.

| Interface | State | What a caller gets |
|---|---|---|
| `/proc/<pid>/ns/` | Real | Ten links: `cgroup`, `ipc`, `mnt`, `net`, `pid`, `pid_for_children`, `time`, `time_for_children`, `user`, and `uts` |
| `NS_GET_NSTYPE`, `NS_GET_USERNS`, `NS_GET_PARENT`, `NS_GET_OWNER_UID` | Real | The answers for an initial namespace, below |
| setns(2) by namespace file or pidfd | Real, into the initial namespaces | Below |
| Other nsfs requests (`NS_GET_MNTNS_ID`, the PID translations, and `NS_MNT_*`) | Not supported | ENOTTY |
| unshare(2) | Not in this phase | ENOSYS |
| A bind mount of a namespace file | Not in this phase | mount(2) refuses it |

## Sources

- namespaces(7) for the links, their text, and the inspection rule; ioctl_ns(2) for the requests and their errors;
  setns(2) for the arguments and errors; statfs(2) for `NSFS_MAGIC`.
- The rust-lang libc crate (0.2.192) for the `CLONE_NEW*`, `NS_GET_*`, `EUSERS`, and `SYS_setns` numbers.
- The inode numbers are the ones the listing in namespaces(7) shows.
- Where the pages leave a result open, a black-box run on Linux 7.0.14 (aarch64, a privileged container in the
  host's PID, IPC, UTS, network, and cgroup namespaces, 22 December 2026) settled it. Those results are marked
  "observed" below.

## The links

Reading a link gives `type:[inode]`, such as `uts:[4026531838]`. The two `_for_children` links name the same
namespaces as `pid` and `time`. Following a link opens the namespace itself, a file of mode 0444 owned by root on
its own device, whose st_dev and st_ino are the same through each process's link. statfs(2) reports `NSFS_MAGIC`.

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

The descriptor `NS_GET_USERNS` gives is read-only and close-on-exec.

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
chroot is not confined on Breenix, as on Linux (chroot(2)). The other joins leave the caller as it was, since it is
already in the namespace.

**One difference from Linux 7.0.** There, a pidfd join of the mount namespace together with a second kind passed
while `CLONE_FS` was shared. setns(2) says it fails, and passing would move the sharer's root too, so Breenix
returns EINVAL.

## Where it lives

`kernel/src/process/namespace.rs` has the kinds and links, `kernel/src/syscall/namespace_rules.rs` the ioctl and
setns rules, and `kernel/src/syscall/namespace.rs` the file and the call. The rules have host tests in
`tools/process-needs-host-tests`. The guest cases are the users suite's `ns-links`, `ns-ioctls`, `ns-setns`, and
`ns-setns-caller`, selected together as `--suite users --case namespace-needs`.
