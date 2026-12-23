# peekfd cases

The daily options are `-n -c -t`. Full coverage adds `-8 -d -h -V`. See
[peekfd(1)](https://man7.org/linux/man-pages/man1/peekfd.1.html) and
[ptrace(2)](https://man7.org/linux/man-pages/man2/ptrace.2.html).

The reference is psmisc 23.7's peekfd in the pinned Debian image. It goes on
waiting after the process it watches has ended, so bcapture, which needs a command
that ends, can record only its diagnostics.

The host tests (`cargo test -p peekfd`) cover the rest, with the bytes that the
reference wrote for the same calls: every byte value, `-8`, the headers, `-n`,
`-d`, `-t`, `-c`, chosen descriptors, failed calls, signals, a new program, and a
kernel without PTRACE_SETOPTIONS. On Linux one more test watches a real process.

## Exceptions

The diagnostic for a process that cannot be traced has no program name (`Error
attaching to pid N`), as in the reference. These differ:

- peekfd ends, with status 0, when the process has ended.
- Reads are shown on every machine. The reference shows none on aarch64.
- `--help` and `--version` print to standard output and exit with status 0.
- A process ID or a descriptor that is not a number is refused. The reference reads
  its leading digits, or 0.
