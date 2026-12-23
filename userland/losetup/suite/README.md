# losetup cases

The daily options are `-a -l -j -f -d -o`. Full coverage adds the rest of
`tools/breplay/options.tsv`'s row. See [losetup(8)](https://man7.org/linux/man-pages/man8/losetup.8.html)
and [loop(4)](https://man7.org/linux/man-pages/man4/loop.4.html).

The reference is mount 2.41.5's losetup in the pinned Debian image. The capture
container has no loop devices, and bcapture hides those of its host with an empty
`/sys/block`. The suite pins the empty lists, the arguments, and what losetup says
of a device that is not there. A replay on Linux needs the same container, with an
empty tmpfs on `/sys/block` (see `tools/breplay/README.md`). macOS and FreeBSD
have no loop driver, so `hosts.tsv` declares the cases that look for one
unsupported there.

The host tests (`cargo test -p losetup`) cover the requests: a device set up,
detached, and changed, each option's effect on them, the search for a free device
and a lost race for one, `--nooverlap`, every column and format of the table, the
warnings, and a kernel that refuses. Their expected texts are what the reference
printed on a real loop device.

## Exceptions

- `-b` together with `--direct-io` applies both. The reference applies one.
- Devices are listed in the order of their numbers.
- A device name with a slash in it is a path as it stands. The reference puts `/dev/`
  before `./loop0` too, and so works on another device than the one named.
- `-J` prints JSON with `-a`, `-j`, and a device too. The reference prints its older
  lines there.
- `-r -L -f` refuses to use a device that is not read-only.
- An offset past the end of the file gets the warning for a file too small.
