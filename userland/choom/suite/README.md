# choom cases

The daily options are `-n -p`. Full coverage adds `-h -V`.
See [choom(1)](https://man7.org/linux/man-pages/man1/choom.1.html) and
[proc_pid_oom_score_adj(5)](https://man7.org/linux/man-pages/man5/proc_pid_oom_score_adj.5.html).
Breenix keeps the adjustment through K44.

The `run` cases set choom's own adjustment and read it back with `cat
/proc/self/oom_score_adj`, so they need the facility and do not run on
macOS or FreeBSD (`hosts.tsv`). `lower` asks an unprivileged caller to go
below its floor and expects the refusal. btest runs `BTEST_UNPRIVILEGED`
only in a privileged suite, so the suite is one: every case sets
`BTEST_ROOT`, `lower` runs as the btest account, and bcapture ran it as
user 65534. The other cases give the same answer as root, because raising
an adjustment needs no privilege and the rest end before any change; on a
host they run as the invoking account (`run unprivileged` in `hosts.tsv`),
and `lower` does not run there.

A command that cannot start makes the reference exit 127, which bcapture
treats as a container failure, so that case is a host test
(`tests/live.rs`) instead.

Showing a process with `-p` alone prints its score from
/proc/PID/oom_score. Breenix has no out-of-memory killer and no score file,
so that report waits on a kernel need for the score. Until then choom
reports that the score cannot be read. The suite shows only absent and
invalid processes, and the host tests cover both reports, setting through
`-p`, refusals, and the command path.
