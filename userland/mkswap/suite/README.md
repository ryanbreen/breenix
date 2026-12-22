# mkswap cases

The daily options are `-L -U -f -p -c -q`. Full coverage adds `-v -e -o -s -F
--verbose --lock -h -V`. See
[mkswap(8)](https://man7.org/linux/man-pages/man8/mkswap.8.html) and
[swapon(2)](https://man7.org/linux/man-pages/man2/swapon.2.html).

The reference is util-linux 2.41.5's mkswap in the pinned Debian image, on
regular files in the capture container's tmpfs. Each case that writes an
area records the file's digest in its tree golden, so the header bytes
(the version, the last page, the UUID, the label, and the signature), the
cleared boot sectors, and the wiped old signatures are all checked. Every
case passes `-U` with a fixed UUID except `uuid-clear` and the refusals,
because the default UUID is random.

A disk label keeps the first 1,024 bytes unless `-f` is given: `mbr` holds
a DOS partition table and `sun` a Sun (SMI) label, and each has a case with
and without `-f`. `bsd` and `bsd64` hold a BSD disklabel in sector 1 and at
byte 64 of sector 0. Here this mkswap departs from the reference on purpose.
The reference clears the first 1,024 bytes, label and all, with or without
`-f`. Its captures without `-f` (the `bsd-label` and `bsd-label-sector-0`
goldens up to commit 614a5c4) hold the same output and file digests that
`bsd-label-force` and `bsd-label-sector-0-force` record. That
loses the slices, and mkswap(8)'s WARNING section names BSD among the
labels to keep. So this mkswap keeps those bytes and warns, as it does for
the other labels, unless `-f` is given. The suite holds only the forced
cases, where both programs agree. The host test
`a_bsd_label_keeps_its_sectors_without_f` checks the unforced case.

`-F` formats only the file it creates: without `-s` it creates none, so
`create-no-size-existing` leaves an existing file whole and `create-blocks`
does not take the block count for a size.

The captures ran with 4 KiB pages, the page size of Breenix on both
architectures. macOS on Apple silicon uses 16 KiB pages, which changes
every size the reference prints and where the signature lands, so the
cases that set up an area are declared unsupported there (`hosts.tsv`).
The host tests (`cargo test -p mkswap`) run the same code with the page
size given: 4 KiB layouts match the captures, and a 16 KiB area has its
signature 16 KiB in.

The container has no block device, so neither the suite nor the host tests
open one; a device's size comes from BLKGETSIZE64, and it is opened with
O_EXCL so that a mounted device is refused. The host tests cover the page
read that `-c` runs on a device (on a regular file, including a page that
cannot be read), holes in a sparse swap file on Linux (`--verbose` lists
them), `-U time` and `-U random`, and the help and version output, which
bcapture does not record.
