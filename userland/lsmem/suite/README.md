# lsmem cases

The daily options are `-a -b -o -J -S --summary`. Full coverage adds `-n -P
-r -s --output-all -h -V`. See
[lsmem(1)](https://man7.org/linux/man-pages/man1/lsmem.1.html).

The reference is util-linux 2.41.5's lsmem in the pinned Debian image. Every
case reads a tree the fixture builds (`fixtures/sysfs.json`)
through `--sysroot`, so no case depends on the
memory of the machine that runs it:

- `breenix` is laid out as Breenix PR #4412 lists its tree: four 128 MiB
  blocks, all online and not removable, with no node links, and zones of
  `DMA32`, `none`, and `Normal`.
- `mixed` has online and offline blocks, removable blocks, a hole, two nodes,
  and mixed zones, so the merged ranges split on each column.
- `odd` has a first block offline, one going offline, two-digit block
  numbers, blocks missing their files, and entries that are not blocks.
- `kib`, `gib`, `tib`, and `bytes` change the block size to show each unit
  and the size in bytes.
- `nosize` has no `block_size_bytes`.

The rest record the refused arguments: unknown columns, empty lists, the
exclusive output forms, `--split` with `--all`, a bad `--summary` value, and
an operand. Every case is unprivileged.

The host tests (`cargo test -p lsmem`) cover the size format at its rounding
edges, the zone spellings, the bad-column message, the default `/sys` tree,
and the help and version output, which bcapture does not record.
