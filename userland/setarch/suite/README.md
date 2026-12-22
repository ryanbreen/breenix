# setarch cases

The daily options are `-R -v --list --show --uname-2.6 -L -3` and the
architecture operand. Full coverage adds `-B -F -I -S -T -X -Z --4gb -h -V`.
See [setarch(8)](https://man7.org/linux/man-pages/man8/setarch.8.html),
[personality(2)](https://man7.org/linux/man-pages/man2/personality.2.html), and
[proc_pid_personality(5)](https://man7.org/linux/man-pages/man5/proc_pid_personality.5.html).

The reference is util-linux 2.41.5's setarch in the pinned Debian image on an
aarch64 kernel. Docker's default seccomp profile refuses most personality(2)
values with EPERM, so bcapture runs setarch's cases without that profile
(still with no capabilities). Each case that sets a persona runs `cat
/proc/self/personality` to show what the kernel stored. That kernel has no
32-bit execution domain, so `linux32` and `armv7l` record its EINVAL, and the
x86 names record an unknown architecture. The `--show=VALUE` cases decode a
persona without the kernel.

The goldens are Linux's answers. Breenix refuses ADDR_COMPAT_LAYOUT,
ADDR_LIMIT_3GB, ADDR_LIMIT_32BIT, READ_IMPLIES_EXEC, MMAP_PAGE_ZERO,
FDPIC_FUNCPTRS, and STICKY_TIMEOUTS with EINVAL (Breenix PR #4413), so on the
guest `compat-layout`, `limit-3gb`, `limit-32bit`, `read-implies-exec`,
`all-flags`, and `verbose-all` report that refusal instead.

macOS and FreeBSD have no personality(2); there setarch reports ENOSYS, so
the cases that set or read a persona are declared unsupported (`hosts.tsv`),
and the cases that read `/proc/self/personality` are inferred so.

bcapture reserves exit statuses above 123, so the host tests (`cargo test -p
setarch`) cover a program that cannot be run (126) or found (127), along with
the persona each request asks for, the names linux32, linux64, uname26, i386,
and x86_64 (where the name is the architecture and `--list` and `--show` are
not options), a kernel that refuses, the default program, and the help and
version output.
