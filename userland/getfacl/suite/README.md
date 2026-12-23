# getfacl cases

The daily options are `-c -R -a -d -n -t`. Full coverage adds `-e -E -s -L
-P -p --one-file-system -v -h`. See
[getfacl(1)](https://man7.org/linux/man-pages/man1/getfacl.1.html).

The reference is acl 2.3.2's getfacl, a layer on the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). The capture's tmpfs keeps no ACL, so
the reference shows the entries each mode gives, as getfacl does on any
filesystem without ACLs; a Breenix case directory keeps none either, so
those entries are what every host shows. The cases cover each listing
option, the walk (one entry per directory, so no case depends on the order
a directory gives), symbolic links on the command line and in a walk,
names read from the standard input, and a missing file.

The comment header names the owner and group. Fixture files belong to
whoever runs the suite, so the header cases list `/`, which root owns
everywhere: `-n` shows 0 for both, and the named case shows the group
`wheel` on macOS and FreeBSD (`hosts.tsv`).

The host tests (`cargo test -p getfacl`) cover output with ACLs, as the
reference printed it on a filesystem that keeps them (effective rights,
`-e`, `-E`, the terminal alignment, default entries, and the `-t` table
with masked permissions in capitals), the flags line, the octal escapes
in a name that `setfacl --restore` reads back, the usage errors,
which bcapture leaves to be written by hand, and the help and version
output.
