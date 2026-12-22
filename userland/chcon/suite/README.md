# chcon cases

The daily options are `-R -t -u -r -v -h --reference`. Full coverage adds
`-l --dereference -H -L -P --preserve-root --no-preserve-root --help
--version`. See [chcon(1)](https://man7.org/linux/man-pages/man1/chcon.1.html)
and [xattr(7)](https://man7.org/linux/man-pages/man7/xattr.7.html).

The reference is coreutils 9.7's chcon in the pinned Debian image, whose
kernel runs without SELinux, as Breenix does. There a context is kept in
the `security.selinux` attribute like any other in the security namespace,
and writing it needs CAP_SYS_ADMIN, so the unprivileged reference is
refused with EPERM. bcapture records that refusal for chcon alone, since
any other EPERM would mean the sandbox got in the way. The fixture's files
have no context, so the partial cases record the refusal to change part of
an unlabeled file, and the recursive cases record the order of the walk
and the names it reports. With `-L`, `preserve-root-below` reaches '/'
through `r/root` and records that it is neither entered nor changed, and
`recursive-follow-cycle` records that `c/loop`, a link to its own
directory, is changed but not entered. `-h` with `-RL` or `-RH` is refused
before the walk starts.

macOS and FreeBSD have no such attribute. There a set is refused with
ENOTSUP, so three cases have host stderr (`hosts.tsv`).

The host tests (`cargo test -p chcon`) use a stand-in for the attribute to
cover what an unprivileged capture cannot: changing part of a labeled
context, a range that holds colons, the refusals of a malformed context and
of a part with a colon, copying `--reference`, following or not following
links, and the help and version output, which bcapture does not record.
