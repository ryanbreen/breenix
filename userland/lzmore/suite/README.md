# lzmore cases

The command takes file names and no daily option. See
[lzmore(1)](https://manpages.debian.org/trixie/xz-utils/lzmore.1.en.html).

The reference is XZ Utils 5.8.1 in the pinned Debian image. The cases run our
more, or the grep that `PAGER` names.

The reference's message for a missing file holds a line number of its shell.
This command writes xz's message for it. A dash is standard input here and a
missing file there. Damaged data gives status 1, where the reference returns 0.
`PAGER` is split at white space and starts no shell, so quotes in it are
literal.

The host tests (`python3 userland/zless/tests/helpers.py DIRECTORY`, with the
directory of the built commands) press the keys of the next-file prompt on a
terminal.
