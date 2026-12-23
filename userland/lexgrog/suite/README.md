# lexgrog cases

The daily options are `-m -c -w -f`. Full coverage adds `-E -d --help --usage --version`
and the long names. See [lexgrog(1)](https://manpages.debian.org/trixie/man-db/lexgrog.1.en.html).

The reference is man-db 2.13.1's lexgrog.

These differ on purpose, and no case records them:

- a page that is not UTF-8 and declares no character set is read as ISO-8859-1,
  where the reference drops the rest of the summary;
- `\f[B]` is a font change, `\[u00E9]` is its character, `\*(lq` and `\*(rq` are
  quotation marks, and `\(rs` is a backslash;
- an empty name, as in `foo,, bar`, is skipped.

The host tests (`cargo test -p lexgrog`) cover those, a missing operand, and the help
and version output, which bcapture does not record.
