# swaplabel cases

The daily options are `-L -U`. Full coverage adds `-h -V`. See
[swaplabel(8)](https://man7.org/linux/man-pages/man8/swaplabel.8.html).

The reference is util-linux 2.41.5's swaplabel in the pinned Debian image.
Each fixture is a 64 KiB file whose 4 KiB header page, as mkswap writes it,
repeats to the end: a labeled area, an unlabeled one, one with the nil UUID,
a big-endian one, the old `SWAP-SPACE` signature, a version 2 header, and a
file with no area. The cases that write record the file's digest in a tree
golden.

The suite needs no privilege and runs on every host. The host tests
(`cargo test -p swaplabel`) add an area made with 16 KiB pages, a file too
short to hold a signature, and the help and version output, which bcapture
does not record.
