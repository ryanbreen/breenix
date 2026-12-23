# uclampset cases

The daily options are `-m -M -p -s`. Full coverage adds `-a -R -v -h -V`. See
[uclampset(1)](https://man7.org/linux/man-pages/man1/uclampset.1.html).

The reference is util-linux 2.41.5's uclampset in the pinned Debian image,
whose kernel has no utilization clamps, as Breenix has none. `command` and
`command-verbose` record the refused change, after which the command does not
run. `system` and `system-min` record the missing limits, and `no-process` a
PID that no task has. A Linux host may have clamps, and other hosts have no
such call, so `hosts.tsv` declares those five unsupported where the answer
differs. The rest record the refused arguments.

What uclampset does on a kernel with clamps was observed by running the
reference and Wonderland's uclampset on one, in a virtual machine. The host
tests (`cargo test -p uclampset`) hold the results over a stand-in kernel.

uclampset differs from the reference in three places:

- `-R` with a value sets reset-on-fork, as the manual says, and chrt(1) shows
  it. On the kernel observed, the reference's `-R` leaves it unset.
- `-a -p 0` acts on uclampset's own threads, 0 being the caller. The reference
  looks for a process 0 and cannot list its tasks.
- The usage that a call with nothing to change prints is Wonderland's own text.
