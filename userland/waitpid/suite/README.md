# waitpid cases

The daily options are `-t -e -v -c`. Full coverage adds `-h -V`.
See [waitpid(1)](https://man7.org/linux/man-pages/man1/waitpid.1.html),
[pidfd_open(2)](https://man7.org/linux/man-pages/man2/pidfd_open.2.html), and
[poll(2)](https://man7.org/linux/man-pages/man2/poll.2.html). Breenix
serves pidfd_open, pidfd_send_signal, and waitid P_PIDFD through K47.

In the pinned container the replay's PID namespace makes PID 1 a process
that outlives every case, so the timeout cases wait on it and time out.
An absent PID shows the error and `--exited`. Host tests cover a process
that exits during the wait, `--count` stopping early, a zero timeout, and
timeout parsing; the bu-sys tests watch a real child exit.
