# chacl cases

The daily options are `-l -b -d -B -R -D`. Full coverage adds `-r --help
--version`. See [chacl(1)](https://man7.org/linux/man-pages/man1/chacl.1.html).

The reference is acl 2.3.2's chacl, a layer on the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). chacl writes and reads the ACL
attribute itself, with no fallback to the mode, so on the capture's tmpfs,
which keeps no ACL, every change and listing fails, while on BreenFS they
succeed. The cases are those that end the same on every filesystem:

- each mode on files that do not exist, which also shows that the exit
  status counts the failures;
- the ACLs the check refuses, with the entry it names counted from 0;
- the text the parser refuses.

The host tests (`cargo test -p chacl`) cover the `-l` listing of ACLs that
files keep, as the reference printed it on a filesystem that keeps them,
`-r` writing each file in the tree (the modes it gives where files keep
ACLs, the exact refusals where they keep none), passing over a link
below the named directory, and leaving a directory it cannot read as it
is, the usage errors, which bcapture leaves to be written by hand, and
the help and version output, which are Wonderland's additions.
