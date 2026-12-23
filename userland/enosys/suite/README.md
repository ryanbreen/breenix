# enosys cases

The daily options are `-s -i -m`. Full coverage adds `-l -d -h -V`. See
[enosys(1)](https://man7.org/linux/man-pages/man1/enosys.1.html) and
[seccomp(2)](https://man7.org/linux/man-pages/man2/seccomp.2.html).

The reference is util-linux 2.41.5's enosys in the pinned Debian image. Each case
that blocks uname(2) runs `uname`, whose diagnostic shows the error the filter
gave. macOS and FreeBSD have no seccomp, so `hosts.tsv` declares the cases that
load a filter unsupported there.

`--list` and `--dump` depend on the machine, so the host tests (`cargo test -p
enosys`) hold their bytes for x86_64 and aarch64, as the reference wrote them on
each. They also cover the order of the calls that load the filter, `--dump` to a
file, and a kernel that refuses.

## Exceptions

- Without a program, the diagnostic is the bare hint `Try 'enosys --help' for more
  information.`, with no `enosys: ` line before it. Those are the reference's bytes,
  as the goldens of `no-program` and `no-arguments` record them.
- An error number above 4095 is refused. The reference takes it, and the call fails
  with 4095.
