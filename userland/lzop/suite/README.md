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
- With `-f`, the reference writes into an existing file and sets the permissions
  of an existing device. Ours gives the target of a link a new file, so another
  hard link keeps the old data, and it leaves devices as they are.
- With `-CC` and `--filter`, the reference writes stored blocks that it then
  refuses. Ours leaves out the sums of the compressed data.
- The reference replaces a file before it reads the next member. Ours waits
  until the whole input has passed. One member that fails, or whose name is
  taken, keeps the others from their names. An input that fails also keeps the
  old output of `-o`. Data for a device or FIFO waits in TMPDIR.
- Ours replaces no file that is also an input, whether by name, by a link, or by
  a second hard link. That output is refused despite `-f`, and the status is 1.
  So `lzop -f f f.lzo` leaves an older `f.lzo` as it is.
- For other bytes after the last member, both print a warning and exit with 2.
  Ours then keeps the input despite `-U`, and replaces no file despite `-f`. With
  `-o`, such bytes in one input keep the others too. If the input has several
  members, or stops inside the magic bytes of another one, the bytes can be a
  damaged member. Ours then restores no file and exits with 1. With `-c` and
  `-t` the status is the reference's.
- An input that was cut exactly between two members looks complete to both.
- Ours follows no link to a directory in a stored path. A link at the stored
  name itself is followed under `-f`, as in the reference.
- For input that differs from the magic bytes in some places, the reference
  guesses at a cause, such as text mode. Ours says `not a lzop file`.
- `--ls`, `--info`, `--sysinfo` (`-I`), and the color options are not supported.
