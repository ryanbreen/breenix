# xzdec cases

The daily options are `-d -k -c -q`. See
[xzdec(1)](https://manpages.debian.org/trixie/xzdec/xzdec.1.en.html).

The reference is the xzdec package 5.8.1 in the pinned Debian image.

The messages are the reference's. Text before a fault is written, and the first
failure ends the run.

A tail of 1 to 11 bytes after the last stream gives `File is corrupt` here and
`Unexpected end of input` in the reference, and padding whose length is not a
multiple of four gives the reverse. The status is 1 in each. BCJ filters are
refused, as they are in [xz](../../xz/suite).
