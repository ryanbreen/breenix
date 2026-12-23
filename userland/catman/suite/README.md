# catman cases

The daily form is `catman -M PATH SECTION`. Full coverage adds `-C -d --help --usage
--version` and the long names. See [catman(8)](https://manpages.debian.org/trixie/man-db/catman.8.en.html).

The reference is man-db 2.13.1's catman.

Each fixture has an `index.db` that our own mandb made from the fixture's pages.
The reference cannot read it, so bcapture replaces it with one that the
reference's mandb makes from the same pages (see `tools/bcapture/README.md`).

The cases compare what catman says. The reference compresses what it writes with
gzip, whose bytes differ, so the host tests check the text.

These differ on purpose, and no case records them:

- MANPATH and MANSECT are honored as catman(8) says, where the reference ignores
  both;
- text is always UTF-8, and tables, equations, and pictures stay as in the
  source without their preprocessors;
- sections with longer names, such as 3pm, are formatted, and a missing cat
  directory is made;
- a page that cannot be formatted is reported as `catman: cannot format NAME:
  REASON`, and the status is then 3;
- the status is 1 after `cannot read database` and `cannot write within`, where the
  reference's is 0.

The host tests (`cargo test -p catman`) cover the text and its time, a page that is
up to date, a page that fails, the variables, a missing index, a directory that
cannot be written, and the help and version output.
