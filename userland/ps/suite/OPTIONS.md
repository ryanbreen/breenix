# ps(1) coverage

The board assigns 80 slots. Count manual option spellings separately, including
aliases. A format field, PID operand or combination such as `aux` adds no slot.
The first four daily groups are `aux`, `-ef`, sorted `-eo`, and selection
with `-p`, `-u` and `--forest`. The fifth, `-L`, reads each task stat under the process ID.

Implemented spellings in the procps interface

```
a -A -a -d --deselect -e -N T r x
-C -G -g --Group --group p -p --pid --ppid -s --sid t -t --tty U -U -u --User --user
-L -f --format j -j o -o u
c --cols --columns --cumulative --delimiter f --forest h n --no-headers --no-heading S --sort --width -H --headers k --lines --rows w -w
--version -V V
```

The remaining slots cover additional selection, formats, date display,
threads and information modes. Refused modes earn no credit. The local
help summary does not implement the separate procps help topics.

Linux captures use absent targets so the headers, diagnostics and status
stay deterministic. The btest workers supply live IDs and names for the
manual cases. The host fixture fixes the accounting clock and credentials
for sorting, tree structure and byte comparisons.
