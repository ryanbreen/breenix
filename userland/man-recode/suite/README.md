# man-recode cases

The daily options are `-t --suffix --in-place`. Full coverage adds `-q -d --help --usage
--version`. See [man-recode(1)](https://manpages.debian.org/trixie/man-db/man-recode.1.en.html).

The reference is man-db 2.13.1's man-recode. The tree goldens record each result.
The fixture's files have mode 0600, because the reference gives that mode to every file
it replaces.

These differ on purpose, and no case records them:

- a replaced file keeps its mode, and a link stays while the file it names is
  converted;
- an unknown character set is an error with a nonzero status that names the file, and
  nothing is written;
- text that the new set lacks, or that does not decode, is an error that leaves the
  file as it was, unless `//IGNORE` or `//TRANSLIT` follows the set. The reference
  leaves the text out, says nothing, and ends with 0;
- a result never replaces another file, such as `p.1` when `p.1.gz` is converted.
  The reference replaces it.

The host tests (`cargo test -p man-recode`) cover those, compressed pages, options that
exclude each other, and the help and version output, which bcapture does not
record.
