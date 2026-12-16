# top

The command follows [top(1)](https://man7.org/linux/man-pages/man1/top.1.html).
Use `top -h` for switches and keys. The default view uses the primary
terminal. Pressing q leaves the most recent frame visible. Enter or space
requests a new sample. Interactive input requires a terminal. Redirected
output keeps the screen controls and separates rows with newlines so
`top -n1 | grep Cpu` selects the CPU summary. The f menu selects visible
columns and the sort key from the default table. The built-in defaults
are the only configuration profile. This version does not read or write
personal configuration files.

Field spelling and the default column widths come from the Linux captures
recorded in `suite/golden/ORACLE`. The reference image predates -A. As in
the current manual, -A must stand alone. The 200 ms first sample interval
comes from the comparison on #3872. CPU ticks use Breenix USER_HZ and memory
uses proc_meminfo(5) units. The kernel reports 0 for iowait, irq, softirq
and steal. Fields dependent on absent status, io, statm or smaps records
have no value. Some fields listed by -O, including namespaces and autogroups,
have no Breenix producer and give an unsupported-field diagnostic.

## Snapshot input

For offline inspection set `BREENIX_TOP_SNAPSHOTS` to a directory containing
numbered filesystem roots. Each contains proc and optionally etc/passwd and
etc/group. Root 0 supplies the baseline, root 1 the first frame, and so on.
Use -n to stop at the last available frame. The clock uses btime plus uptime.
For -p0, make 0/proc/self a relative link to the recorded PID. Signal and
priority actions cannot affect live tasks during replay.

The batch golden is the unchanged output of bcapture --linux. The capture
fixture reconstructs the displayed measurements as proc records, including
page counts and CPU deltas. A fresh live capture will have different values
and needs a matching fixture. The independent workers fixture puts recent
CPU activity and the largest resident set on different tasks, with a FIFO
priority, a long name and unequal thread counts. Its terminal cases use the
runner's 80-column window with a stale COLUMNS value. The expected terminal
bytes follow the bu-screen protocol and include the final carriage return.

In `workers`, PID 7 starts after the baseline and earns 15 of the next
60 ticks (25.0%). PID 9 keeps its 20 lifetime ticks (0.0% this interval).
`geometry` sorts PID 9 first by nTH and checks that rt, 12.0g, 2.3g and
1.0g fit before the state and CPU columns. `nlwp` checks the rejected
spelling. `no-tty` supplies TERM without a terminal to reach the tty check.

`broken-pipe` reads the first five bytes of `top -b -d0 -p0 -o nMin`,
then closes the pipe. The prefix and empty stderr come from the same
Linux image as `no-tty`, with -n1 added for capture. A direct pipe
comparison on #3887 established the reference status of 0. The case
is manual because bcapture --linux cannot close the reader after a prefix.
