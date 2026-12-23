# whatis cases

The daily options are `-r -w -s -l -M`. Full coverage adds `-d -v -C -L -m --help
--usage --version` and the long names. See [whatis(1)](https://manpages.debian.org/trixie/man-db/whatis.1.en.html).

The reference is man-db 2.13.1's whatis.

Each fixture has an `index.db` that our own mandb made from the fixture's pages.
The reference cannot read it, so bcapture replaces it with one that the
reference's mandb makes from the same pages (see `tools/bcapture/README.md`).

As in the reference, `KEYWORD: nothing appropriate.` has no command name before it,
as `missing.err` records.

Two things differ on purpose, and no case records them. Without a keyword,
`whatis what?` goes to standard error and not to standard output. A language's
directories are searched with the most specific first (`fr_FR.UTF-8`, `fr_FR`,
`fr.UTF-8`, and `fr`), where the reference has the file system's order.

The host tests (`cargo test -p whatis`) cover those, a translation's index in a cache
that MANDB_MAP names, and the help and version output, which bcapture does not
record.
