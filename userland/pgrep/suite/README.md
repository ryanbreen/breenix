# Process selection cases

The board groups pgrep, pkill and pidwait together. The daily list is
`-f -u -x -l -a -n -o -P`. Per pgrep(1), only pgrep lists names and command
lines. The alias cases check that both listing switches give syntax errors
before any action. The remaining daily selectors apply to all three.

Shared additions are `-c -g -G -i -r -s -t -U --inverse -A -F -H -O --signal`.
Only pgrep adds `-d -Q`, only pkill adds `-e`. The short form of inverse
is unavailable in pkill. pgrep, pkill and pidwait use `--env` for initial
environment entries and `-L` for locked PID files. The thread selector
`-w` applies to pgrep and pidwait. Only pkill queues a value with `-q`.
The pinned Linux pidwait rejects `-w`, so thread selection follows the
current pgrep(1) manual and uses host fixtures. Newer manual options
`-p` and `--quiet` are outside this tally. `--cgroup` matches cgroup v2
paths, so it selects no process where /proc/PID/cgroup is absent.
Namespace and memory release diagnostics do not count.

The Linux reference supplies deterministic static cases. Dynamic cases
use btest's verified parent and child names. The parent holds the children
until the command finishes, so a host test drives the wait loop through
exit and PID replacement without a timing dependency.
