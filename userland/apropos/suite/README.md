# apropos cases

The daily options are `-e -r -w -a -s -l -M`. Full coverage adds `-d -v -C -L -m
--help --usage --version` and the long names. See
[apropos(1)](https://manpages.debian.org/trixie/man-db/apropos.1.en.html).

The reference is man-db 2.13.1's apropos.

Each fixture has an `index.db` that our own mandb made from the fixture's pages.
The reference cannot read it, so bcapture replaces it with one that the
reference's mandb makes from the same pages (see `tools/bcapture/README.md`).

As in the reference, `KEYWORD: nothing appropriate.` has no command name before it,
as `missing.err` records. With `-a`, the status is 0 when any keyword matched, even
if no page has them all (`and-none`).

Two things differ on purpose, and no case records them. With `-w`, a pattern is also
tried on the last word of a summary, which the reference skips. Without a
keyword, `apropos what?` goes to standard error and not to standard output.

The host tests (`cargo test -p apropos`) cover those, the help and version
output, which bcapture does not record, and a hierarchy with only the
image builder's whatis file.
