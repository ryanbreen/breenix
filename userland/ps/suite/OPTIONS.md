# ps(1) coverage

The board assigns 80 slots. Count manual option spellings separately, including
aliases. A format field, PID operand or combination such as `aux` adds no slot.
The first four daily groups are `aux`, `-ef`, sorted `-eo`, and selection
with `-p`, `-u` and `--forest`. The fifth, `-L`, reads each task stat under the process ID.

Board mapping for the procps interface, including the wave 4 additions on the last line

```
a -A -a -d --deselect -e -N T r x
-C -G -g --Group --group p -p --pid --ppid -s --sid t -t --tty U -U -u --User --user
-L -f --format j -j o -o u
c --cols --columns --cumulative --delimiter f --forest h n --no-headers --no-heading S --sort --width -H --headers k --lines --rows w -w
--version -V V
q -q --quick-pid -F l -l -O -P s v X -D --date-format e --signames H m -m -T
```

The board stops at 80. Other supported forms include BSD `O`, `-c`,
`-y` and the field list `L`. The local help summary does not implement
the separate procps help topics. SELinux (`-M`, `Z`, `-Z`, `--context`,
`label` and `context`), cgroup and namespace requests fail without credit.

Field names, presets and selection rules follow [ps(1)](https://man7.org/linux/man-pages/man1/ps.1.html).
The pinned reference predates `fds` and `environ`. The host fixture checks
those directly. It counts numeric directory entries, including dangling
links. Memory sizes use writable ranges for `size`, smaps counters for
`pss` and `uss`, and stat code bounds for `trs`. `drs` subtracts the code
span from virtual size before conversion to KiB. Breenix currently reports
zero for both bounds, so `trs` is zero and `drs` equals VSZ. Listing multiple tasks reads these files once per selected PID.

A missing value prints `-`. In particular, Breenix reserves the stat slots
for flags, registers, stack address and wait channel. It lacks autogroup,
container, service manager, NUMA, huge page, OOM and capability reports.
These fields do not count toward coverage. The X preset displays the
available identity, state, terminal, time and command alongside placeholders.

Linux captures use absent targets so the headers, diagnostics and status
stay deterministic. The btest workers supply live IDs and names for the
manual cases. The host fixture fixes the accounting clock and credentials
for sorting, tree structure and byte comparisons.
