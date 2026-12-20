# lzop fixtures

Capture with `bcapture --linux --cross-decode lzop userland/lzop/suite`, with
the image ID in `golden/ORACLE`. The reference is lzop 1.04-2+b1. Its file
format is described in [docs/lzop-format.md](../../../docs/lzop-format.md).

The 13 rows with the fixture `compressed-member` run our encoder on a file of
275,000 bytes, so a second block starts inside it. The reference has to decode
each stream before bcapture keeps it. Files in the fixture `plain` are too
short to shrink. The reference and ours both store them, so those goldens are
the reference's own bytes.

The reference wrote the compressed inputs here. `corpus` joins 40 streams for
entries of `round-trip.py` with seed 20261219, across the nine levels and eight
sets of checksum and filter options. `bad.lzo` has one bit changed in its sum of
the plain bytes, and `cut.lzo` lacks its last nine bytes.

`round-trip.py` runs 200 larger entries in both directions:

    python3 userland/lzop/round-trip.py IMAGE_ID HOST_LZOP LINUX_LZOP

## Where ours differs

These rows are manual:

- `failure-keeps-output` and `cut-keeps-output`. The reference empties an
  existing output file before it reads the input. Ours leaves the file alone
  until its checks pass.
- `truncate`. For standard input that ends early, the reference prints an
  unrelated system error. Ours says `unexpected end of file`.
- Usage errors. The reference prints its usage line after them.

Other differences have no row:

- After `-tv`, the reference counts a file that failed among those
  "successfully tested". Ours counts only files that passed.
- The reference restores set-ID bits from the header. Ours drops them.
- With `-f`, the reference writes through a symbolic link. Ours replaces a link
  to a file, as our bzip2 does, and writes through a link to a device or pipe.
- With `-CC` and `--filter`, the reference writes stored blocks that it then
  refuses. Ours leaves out the sums of the compressed data.
- The reference replaces a file before it reads the next member. Ours waits
  until the whole input has passed. An input that fails also keeps the old
  output of `-o`.
- Ours follows no link in a stored path. Under `-f` a stored name replaces a
  device or a link to one.
- For input that differs from the magic bytes in some places, the reference
  guesses at a cause, such as text mode. Ours says `not a lzop file`.
- `--ls`, `--info`, `--sysinfo` (`-I`), and the color options are not supported.
