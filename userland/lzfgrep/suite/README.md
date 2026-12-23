# lzfgrep cases

The daily options are `-i -n -c -l -v -q`. See
[lzfgrep(1)](https://manpages.debian.org/trixie/xz-utils/lzfgrep.1.en.html).

The reference is XZ Utils 5.8.1 in the pinned Debian image. The cases run our
grep. xzgrep's suite covers the shared code, and these cases cover the matcher
that `lzfgrep` selects with `.lzma` files.

Diagnostics about an input keep the reference's bytes, which begin with `xz:`
because xz writes them there.
