# chmem cases

The daily options are `-b -d -e -v`. Full coverage adds `-z -h -V`. See
[chmem(8)](https://man7.org/linux/man-pages/man8/chmem.8.html).

The reference is util-linux 2.41.5's chmem in the pinned Debian image. chmem has
no option for another sysfs, so every case is a `BTEST_ACCOUNTS` case, whose
own directory is the root directory: the fixture's `sys/devices/system/memory`
is what chmem reads and writes. bcapture gives the reference the same tree at
`/sys`. No case reaches the memory of the machine that runs it. The suite is
all root, and hosts declare it privileged.

- `eight` has three online blocks and five offline ones that can be movable.
- `zones` has blocks in different zones, and one that can be in none.
- `plain` has no `valid_zones` files, and a hole.
- `fixed` has blocks whose `state` is a directory, which stands for a block
  that the kernel refuses to change.
- `none` has no memory blocks.

The cases with a tree record what was written to the `state` files. A plain
file keeps the end of a longer old state, where sysfs takes each write whole.

chmem differs from the reference in four places, which the host tests (`cargo
test -p chmem`) cover:

- With no memory blocks, `--help` and `--version` still answer. The reference
  reports that it cannot read them.
- An empty operand is refused as a size or a block number. The reference ends
  on a signal, or names it `(null)`.
- A range without both its ends (`0x08000000-`, `3-`) is refused. The reference
  takes the end that is there for a size or a block, so `-d 0x08000000-` takes
  other memory offline.
- `-d -z` takes offline only blocks whose `valid_zones` names the zone. The
  reference ignores the zone, for every block, when the first block has no such
  file. For `-e` both do that, as `zone-ignored` records.
