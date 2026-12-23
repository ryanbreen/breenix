# nameif cases

The daily options are `-c -s`, with name and address pairs as operands. See
[nameif(8)](https://man7.org/linux/man-pages/man8/nameif.8.html) and
[netdevice(7)](https://man7.org/linux/man-pages/man7/netdevice.7.html).

The reference is net-tools 2.10's nameif in the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). The capture container has only the
loopback interface. The suite pins how nameif reads its pairs, from operands
and from the configuration files in `fixtures/mactab.json`: the spellings of
an address it accepts, the ones it refuses and the argument or line it names,
names of 16 bytes or more, comments and blank lines, a missing file, `-s`
(which sends the diagnostics to syslog, so the case's standard error is
empty), and pairs that match no interface, reported last first.
`rename-refused` asks to rename `lo`, whose address is all zeros: renaming
needs CAP_NET_ADMIN, which the case does not have.

Every case sets `BTEST_ROOT` and `BTEST_UNPRIVILEGED`, so btest and breplay
run it as an ordinary account, as bcapture runs the reference, and the suite
is never mixed. bcapture records the reference's `Operation not permitted`
for these cases (`tools/bcapture/README.md`), because the refusal is the
behavior the case pins. breplay lets this suite read `/proc` for the
interface list. macOS and FreeBSD have neither `/proc/net/dev` nor
SIOCSIFNAME, so `hosts.tsv` declares `rename-refused` unsupported there.

## Exceptions

The reference's diagnostics carry no program name (`interface 'n' not
found`), and its usage mistakes print the usage and exit with 0. This nameif
keeps those bytes, as the goldens record them. Its line numbers count entry
lines only, as the reference's do: comments and blank lines are not counted.
A file that `-c` names is read even with pairs on the command line, and a
missing one is an error, as the reference behaves.

The reference has no `--help` or `--version`. This nameif adds them, as the
conventions ask: each writes to standard output and exits with 0. As `-c`'s
file, or after `--`, they are not options.

## Host tests

The host tests (`cargo test -p nameif`) cover what the container cannot: an
interface renamed after its address, one already named, a refusal that
stops the run, the last of several pairs for one address winning, the
default `/etc/mactab`, syslog, and the address and name rules. On Breenix,
nameif needs SIOCGIFHWADDR, SIOCSIFNAME, and `/proc/net/dev`.
