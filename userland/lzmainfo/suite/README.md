# lzmainfo cases

The command takes file names and no daily option. See
[lzmainfo(1)](https://manpages.debian.org/trixie/xz-utils/lzmainfo.1.en.html).

The reference is XZ Utils 5.8.1 in the pinned Debian image.

The empty first line, and the one after each file that opens, are the
reference's. The files are headers followed by a short stream, since the
command reads 13 bytes and no more. The host tests (`cargo test -p lzmainfo`)
cover the edges of the rounding and of the settings that a header can hold.
