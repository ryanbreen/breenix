# fsfreeze cases

The daily options are `-f -u`. Full coverage adds `-h -V`. See
[fsfreeze(8)](https://man7.org/linux/man-pages/man8/fsfreeze.8.html).

The reference is util-linux 2.41.5's fsfreeze in the pinned Debian image. The
requests need CAP_SYS_ADMIN, so every case is a root case, and bcapture gives
fsfreeze's root cases that one capability back. The cases freeze only
`/proc`, which neither Linux nor Breenix can freeze (EOPNOTSUPP), and thaw the
fixture's directory, which is not frozen (EINVAL); no case freezes a
filesystem that a guest or a host is using. The rest record the checks made
before the request: the exclusive options, the missing action, the missing or
extra operand, a path that cannot be opened, and one that is not a directory
after its links are followed.

Linux answers a thaw of `/proc` with EINVAL; Breenix answers EOPNOTSUPP for
both requests on procfs (Breenix PR #4422), so `unfreeze-proc` differs there.

Host replay runs as an ordinary account: the cases that end before the
request run there (`hosts.tsv`), and the others need root.

The host tests (`cargo test -p fsfreeze`) cover a freeze and a thaw that
succeed, a refused second freeze, the request the kernel gets, and the help
and version output, which bcapture does not record.

One check is Wonderland's own: `-f` refuses a directory that is not the
root of a mount (`fsfreeze: DIR: is not a mount point`, status 1), so a
mount point whose volume is absent does not freeze the filesystem below
it. The parent is looked up as `..` of the directory already open, not by
name, so a volume mounted above it after the open cannot pass the check
for it. The reference makes no such check, and no case freezes such a
directory; the host tests cover it, and the thaw cases, which make no
check, still record the reference's answer.
