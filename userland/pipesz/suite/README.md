# pipesz cases

The daily options are `-g -s -f -n -v`. Full coverage adds `-i -o -e -c -q
-h -V`. See [pipesz(1)](https://man7.org/linux/man-pages/man1/pipesz.1.html),
[pipe(7)](https://man7.org/linux/man-pages/man7/pipe.7.html), and
[fcntl(2)](https://man7.org/linux/man-pages/man2/fcntl.2.html) on
F_SETPIPE_SZ and F_GETPIPE_SZ. Breenix serves both through K45.

The cases act on the replay's standard output, which is a pipe, and on
`plain.txt` from the `plain` fixture, a regular file that every query and
set refuses. Cases that reach the kernel need pipe sizes, which macOS and
FreeBSD lack (`hosts.tsv`); the argument errors run everywhere. A command
that cannot start, given after `--` or before the options, makes the
reference exit 127, which bcapture treats as a container failure, so those
cases are host tests (`tests/live.rs`) instead.

The reference's standard input in the pinned container is a pipe the
runner owns, so a `--stdin` case would record the runner's buffer. The
suite has none; `--stdin` names descriptor 0 as `--fd 0` would, and
`get-fd` covers descriptors by number. The reference prints an unknown option message
twice, and the suite does not copy that. Host tests cover target order,
failed FIONREAD calls counted as nothing unread, `--check` and `--quiet`,
files, the last size winning, and the end of the options at the command.
