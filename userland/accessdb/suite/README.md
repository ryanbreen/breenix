# accessdb cases

The daily form is `accessdb FILE`. Full coverage adds `-d --help --usage --version`
and the default file. See [accessdb(8)](https://manpages.debian.org/trixie/man-db/accessdb.8.en.html).

The reference is man-db 2.13.1's accessdb.

Each fixture has an `index.db` that our own mandb made from the fixture's pages.
The reference cannot read it, so bcapture replaces it with one that the
reference's mandb makes from the same pages (see `tools/bcapture/README.md`).

Our output has the reference's form, including the `$version$` line with the
version of its database, so that the entries can be compared. A file that is not an
index is refused with "Invalid argument", where the reference's words depend on its
database library.

The host tests (`cargo test -p accessdb`) cover that and the help and version
output, which bcapture does not record.
