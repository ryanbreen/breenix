# iptunnel cases

The daily commands are `show`, `add`, `change`, and `del`. Full coverage adds
`-s -h -V`. See [iptunnel(8)](https://man7.org/linux/man-pages/man8/iptunnel.8.html) and
[netdevice(7)](https://man7.org/linux/man-pages/man7/netdevice.7.html).

The reference is net-tools 2.10's iptunnel in the pinned Debian image. Every case
sets `BTEST_ROOT` and `BTEST_UNPRIVILEGED`, so btest and breplay run it as an
ordinary account, as bcapture runs the reference, and the suite is never mixed. The
kernel refuses that account a change, and the suite pins the refusal. bcapture
records it, and the reference's exit status 255 (`tools/bcapture/README.md`).
breplay lets the suite read `/proc` for the interface list. macOS and FreeBSD lack
the tunnel requests, so `hosts.tsv` declares the cases that make one unsupported
there.

The host tests (`cargo test -p iptunnel`) cover the bytes of each request, what
`show` prints for each kind of tunnel and which tunnels it selects, the counters,
the usage mistakes, and a kernel without tunnels, whose refusal iptunnel reports.

## Exceptions

As in net-tools, a diagnostic has no program name (`ioctl: Operation not
permitted`), a wrong address is reported by `ip:`, a refused tunnel exits with
status 255, and bad usage exits with status 3. `show mode gre` without a name shows
`gre0` alone, even with an address that does not match, but a `dev` that does not
exist is an error there too. This iptunnel keeps those bytes and statuses, and these
differ:

- `change NAME` changes the device NAME. The reference sends the request to the
  first device of the kind instead.
- With `-s`, the `Mcasts` column holds the multicast counter, and the counters are
  also printed for a tunnel that is named.
- A name of more than 15 bytes is refused, not cut.
- An interface that is not a tunnel is refused with `ioctl: Operation not
  supported`.
