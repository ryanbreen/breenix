# manconv cases

The daily options are `-f -t`. Full coverage adds `-q -d --help --usage --version` and
the long names. See [manconv(1)](https://manpages.debian.org/trixie/man-db/manconv.1.en.html).

The reference is man-db 2.13.1's manconv, which Debian keeps in
/usr/libexec/man-db.

These differ on purpose, and no case records them. An unknown character set is an
error with status 2 and no output, where the reference may write the page's first
line and succeed. The character sets are iconv(1)'s, which has none of the Chinese,
Japanese, Korean, Thai, Vietnamese, and Armenian sets the reference takes from
its C library.

The host tests (`cargo test -p manconv`) cover an unknown set, a page whose set shows
only near its end, and the help and version output, which bcapture does not
record.
