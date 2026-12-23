# ipmaddr cases

The daily commands are `show`, `add`, and `del`. Full coverage adds `-V -h
-s`. See [ipmaddr(8)](https://man7.org/linux/man-pages/man8/ipmaddr.8.html),
[netdevice(7)](https://man7.org/linux/man-pages/man7/netdevice.7.html), and
[proc(5)](https://man7.org/linux/man-pages/man5/proc.5.html).

The reference is net-tools 2.10's ipmaddr in the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). The capture container has only the
loopback interface. The suite pins `show`'s grammar (a device by `dev` or by
a bare word, the families, the short and `ls` spellings, and `-s`) on a
device with no groups, and `add`, `del`, and `delete` in their spellings and
address forms, which the kernel refuses without CAP_NET_ADMIN.

Every case sets `BTEST_ROOT` and `BTEST_UNPRIVILEGED`, so btest and breplay
run it as an ordinary account, as bcapture runs the reference, and the suite
is never mixed. bcapture records the reference's `ioctl: Operation not
permitted` for these cases (`tools/bcapture/README.md`), because the refusal
is the behavior the case pins. breplay lets this suite read `/proc` for the
multicast tables. macOS and FreeBSD lack SIOCADDMULTI and SIOCDELMULTI as
Linux defines them, so `hosts.tsv` declares the `add` and `del` cases
unsupported there.

## Exceptions

The reference's errors carry no program name (`ioctl: Operation not
permitted`), and a usage mistake exits with status 3. This ipmaddr keeps
those bytes and that status. Its `-V` prints Wonderland's version line.
The reference's usage text names `-version`, which it refuses as a usage
mistake, as it refuses `-help`; the forms that work are `-V`, `--version`,
`-h`, `--help`, and their prefixes. This ipmaddr keeps that text and those
refusals, and its manual names the working forms.

## Host tests

The host tests (`cargo test -p ipmaddr`) cover the tables the container
cannot fill: each interface's groups by index from `/proc/net/dev_mcast`,
`/proc/net/igmp`, and `/proc/net/igmp6`, selecting a device and a family, a
missing table (Breenix lists the IPv4 table's heading and no groups), the
request `add` and `del` send, a refusal, the usage mistakes, and the prefix
matching. On Breenix, ipmaddr needs SIOCADDMULTI, SIOCDELMULTI, and the
tables under `/proc/net`.
