# getsubids cases

The daily option is `-g`. Full coverage adds `-h --help --version`. See
[getsubids(1)](https://man7.org/linux/man-pages/man1/getsubids.1.html) and
[subuid(5)](https://man7.org/linux/man-pages/man5/subuid.5.html).

The reference is shadow 4.17.5's getsubids (Debian's uidmap) in the pinned
image. Its answers come from /etc/subuid, /etc/subgid, and /etc/passwd, so
every case but one runs with the fixture's account files (`BTEST_ACCOUNTS`),
which bcapture mounts over the container's and btest provides through a
root; the suite is privileged. The fixture lists ranges by login name and
by user ID, with comments, blank lines, numbers in octal and hexadecimal,
and lines that do not parse.

`group-no-user` fails before reading any file, so it needs no account files
and runs unprivileged on a host (`hosts.tsv`); the others need the fixture
and are declared privileged there.

Every failure, an absent user included, prints the reference's bare
`Error fetching ranges` with no `getsubids:` prefix. That is the one
exception to the `cmd: message` convention in this command, and
CONTRIBUTING.md allows it: a drop-in getsubids keeps the reference's bytes,
which the failure cases' goldens record.

The reference prints its usage on standard error for `-h` or no argument,
which bcapture does not record, and it takes `--help` and `--version` for
user names. This getsubids keeps its usage for `-h` and adds `--help` and
`--version`; the host tests (`cargo test -p getsubids`) cover all three,
and the number syntax.
