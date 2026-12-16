# top

The command follows [top(1)](https://man7.org/linux/man-pages/man1/top.1.html).
Use `top -h` for switches and keys. The default view uses the primary
terminal. Pressing q leaves the most recent frame visible. Enter or space
requests a new sample. Interactive input requires a terminal. Redirected
output keeps the screen controls and separates rows with newlines so
`top -n1 | grep Cpu` selects the CPU summary. Press h in the monitor for the keyboard guide.

## Keyboard controls

The board has six daily and 25 full slots. Section 1 of the manual has
20 switches. For #3877 the remaining five slots map to these controls.

| Control | Use |
| --- | --- |
| f | Move with arrows, toggle with d or space, sort with s. Right picks up a column. Left or Enter puts it down. |
| A | Show four independent windows. Use a/w to cycle, g to select, G to rename, - or _ to toggle visibility, = or + to reset limits. |
| W | Save the current layouts, filters, colors, units and delay. |
| Y | Inspect a PID. Choose a source with arrows and Enter. Use / or L to find text, n or & to repeat. Ctrl-K, Ctrl-N, Ctrl-U, Ctrl-L and Ctrl-O show live arguments, environment, groups, messages and filters. Tab and Shift-Tab select elements. |
| Z | Choose summary, message, heading, task or running-task color with S/M/H/T/X. Use 0 through 7 or @, Enter to keep, q to discard. Use z to enable color. |

In a tree (V), F follows the first visible parent. X changes fixed column
widths and Ctrl-E cycles time scales. Press 4 for adjacent CPU summaries,
! to combine consecutive CPUs, ^ for physical cores and 5 to select
multi-threaded or single-threaded cores on a mixed system. These last
two views require topology records. The x86 reader uses APIC IDs and
the CPUID SMT shift because Breenix reports logical indices as core IDs.

## Settings

W uses an existing `$HOME/.toprc`, otherwise `procps/toprc` under an absolute
`$XDG_CONFIG_HOME` or `$HOME/.config`. The settings encoding is specific
to Breenix. A local file takes precedence over `/etc/topdefaultrc`.
The -A switch ignores both. The two-line system restriction file
`/etc/toprc` still applies to ordinary users. Its first line can specify
`s` and the second a delay in seconds.

Y offers status, maps and I/O. Append a tab-separated type, label and
path or command to the settings file to add a source. Types are `file`
and `pipe`. The label appears in the menu and `%d` expands to the selected
PID. Selecting a pipe runs the configured command through the shell.
Secure mode and replay disable these commands.

Field spelling and the default column widths come from the Linux captures
recorded in `suite/golden/ORACLE`. The reference image predates -A. As in
the current manual, -A must stand alone. The 200 ms first sample interval
comes from the comparison on #3872. CPU ticks use Breenix USER_HZ and memory
uses proc_meminfo(5) units. The kernel reports 0 for iowait, irq, softirq
and steal. DATA uses statm page counts. The optional smaps read supplies RSS, PSS,
USS, swap and the file, private anonymous and shared anonymous portions
of RSS and PSS. Breenix reports Anonymous per mapping. A mixed mapping
without a proportional breakdown contributes no guessed split.
CLS uses stat field 41. The field menu includes CLS, nFD and Docker
from the newer manual. The captured -O listing retains its original order.

Breenix lacks WCHAN, CGROUPS, CGNAME, OOMa, OOMs, LXC, Docker, AGID,
AGNI, NU, LOGID and namespace inodes (nsCGROUP, nsIPC, nsMNT, nsNET,
nsPID, nsTIME, nsUSER, nsUTS). Those columns show a dash, or -1 for
AGID, NU and LOGID per section 3a. They retain the unsupported sort
diagnostic and count as no measurements. The retired nDRT column is
zero by definition. Breenix also writes zero for Flags and Swap.
There is no NUMA node breakdown for 2/3, capability list for Ctrl-A
or autogroup to renice with Ctrl-R.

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
