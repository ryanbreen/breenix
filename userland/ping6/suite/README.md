# ping6 cases

The daily options are `-c -i -w -W -s -q -n -I -t`. Full coverage adds
`-3 -4 -6 -a -A -b -B -C -d -D -e -f -H -l -L -m -M -O -p -Q -r -R -S -T -U -v`,
`--help`, and `--version`. See
[ping(8)](https://man7.org/linux/man-pages/man8/ping.8.html).

The reference is iputils 20240905's ping in the capture image, run under the
name ping6. Every request goes to `::1`, the container's own loopback, and the
suite is unprivileged. The times in the replies and totals differ on each run,
so after a capture each is replaced by `{time}`, which matches any number
(`BTEST_TIME`).

ping6 is ping with IPv6 as its default, one program, so this suite covers
`ping -6` as well. The host tests (`cargo test -p ping`, and bu-sys's for the
socket) cover the option values, the figures, the schedule of `-A`, `-f`,
`-c`, and `-w`, and a reply whose data changed.

A guest needs IPv6 sockets for the cases that send. Without them ping6 prints
the error of socket(2), and only the cases that end before a socket is opened
pass.

These answers are Wonderland's own:

- Flow labels (`-F`) and node information queries (`-N`) are not supported.
  Each is an error with status 2.
- A usage error prints one line and `Try 'ping6 --help' for more information.`
- The long names `--count`, `--interval`, `--linger`, `--size`, and `--quiet`
  are ping's, and the reference has none of them.
- `-v` leaves out the reference's lines about its sockets and lookups.
- A request that cannot be sent is reported and counted as an error, and an
  unreachable network ends the run. The reference waits without a word.
- A damaged reply is marked `(damaged at data byte N)`.
- `-I` with an interface and `-B` works for an ordinary user.
- An ICMPv6 error whose code the reference was not seen to name gets the name
  that RFC 4443 gives it.
