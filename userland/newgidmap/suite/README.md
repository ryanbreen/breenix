# newgidmap cases

newgidmap has no options but `--help` and `--version`, which Wonderland adds.
See [newgidmap(1)](https://man7.org/linux/man-pages/man1/newgidmap.1.html) and
[subgid(5)](https://man7.org/linux/man-pages/man5/subgid.5.html).

The reference is shadow 4.17.5's newgidmap (Debian's uidmap) in the pinned
image. The cases, their target, their privilege, and the host tests that cover
the rest are those of newuidmap, whose code this command shares; see
[newuidmap's cases](../../newuidmap/suite/README.md). They need an
`/etc/subgid` that gives root nothing.

The differences are newuidmap's, with `/etc/subgid` for `/etc/subuid`, and two
more about `/proc/PID/setgroups`, to which newgidmap writes `deny` when the
caller maps no more than its own group:

- A process without that file is refused. The reference goes on without it.
- A failed write is reported on one line.
