# chcpu cases

The daily options are `-d -e`. Full coverage adds `-c -g -p -r -h -V`. See
[chcpu(8)](https://man7.org/linux/man-pages/man8/chcpu.8.html).

The reference is util-linux 2.41.5's chcpu in the pinned Debian image. chcpu has
no option for another sysfs, so the cases that reach it are `BTEST_ACCOUNTS`
cases, whose own directory is the root directory: the fixture's
`sys/devices/system/cpu` is what chcpu reads and writes. bcapture gives the
reference the same tree at `/sys`. No case reaches the CPUs of the machine that
runs it. The suite is all root; hosts declare those cases privileged, and run the
cases for refused arguments as an ordinary account.

- `six` has six CPUs, two of them offline, and a first CPU that cannot go
  offline.
- `other` adds the files to configure, dispatch, and rescan.
- `fixed` has CPUs whose `online` is a directory, which stands for a CPU that
  the kernel refuses to change.

The cases with a tree record what was written.

chcpu differs from the reference in one place, which the host tests (`cargo
test -p chcpu`) cover: a list joined to its option works, as in `-d1` and
`--enable=4`. The reference takes the option's own text as part of the list and
refuses it.
