# zsoelim cases

The daily form is `zsoelim FILE`. Full coverage adds `-C -d -h --help --usage --version`.
See [zsoelim(1)](https://manpages.debian.org/trixie/man-db/zsoelim.1.en.html).

The reference is man-db 2.13.1's zsoelim, which Debian keeps in
/usr/libexec/man-db.

These differ on purpose, and no case records them:

- line numbers after a first line of preprocessor letters are right, where the
  reference's are one too low;
- the text after a file's name in a request is dropped, and a name may hold
  quotation marks;
- several operands work, where the reference stops with a segmentation fault.

The host tests (`cargo test -p zsoelim`) cover the line numbers, several operands,
compressed files, a file that includes itself, and the help and version output, which
bcapture does not record.
