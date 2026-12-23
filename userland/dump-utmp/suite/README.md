# dump-utmp cases

The daily options are `-r -R -n`. Full coverage adds `-h --version`. See
[dump-utmp(8)](https://manpages.debian.org/trixie/acct/dump-utmp.8.en.html).

The reference is GNU acct 6.6.4's dump-utmp in the pinned Debian image. The
fixture's files are login records in utmp(5)'s 400-byte form, which dump-utmp
tells from the 384-byte form by the file. `fields` has every record type, the
longest names, IDs that do not print, and times and types out of the usual
range. Every case is unprivileged.

`stdin-cut` is the first 1,152 bytes of `stdin`: two whole records and part of a
third, at a length that three 384-byte records would have too.

A file that does not open is reported in the reference's own words, `couldn't
open file 'missing': No such file or directory`, with no `dump-utmp:` prefix.
That is this command's one exception to the `cmd: message` convention, which
CONTRIBUTING.md allows: dump-utmp keeps the reference's bytes, as the golden
`missing.err` records them.

dump-utmp differs from the reference in these places, which the host tests
(`cargo test -p dump-utmp`) cover:

- `-r` with a partial record at the end of the file prints the whole records.
  The reference ends on a signal.
- `-h` succeeds. The reference prints its usage with status 1.
- `--version` is added.
