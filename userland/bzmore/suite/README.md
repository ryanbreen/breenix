# bzmore cases

The command takes file names and no daily option. See
[bzmore(1)](https://manpages.debian.org/trixie/bzip2/bzmore.1.en.html).

The reference is bzip2 1.0.8 in the pinned Debian image. The cases write to a
pipe, where the command copies the text and never starts a pager.

Diagnostics about an input keep the reference's bytes, which begin with
`bzip2:` because bzip2 writes them there. A missing file does not change the
status.

The host tests (`python3 userland/zless/tests/helpers.py DIRECTORY`, with the
directory of the built commands) press the keys of the next-file prompt on a
terminal.

The reference passes a name that begins with a dash to bzip2 as an option. Here
it is a file name. The reference does not find `NAME.bz2` for `NAME`, though
its manual page says that it does, and it says nothing about damaged data. This
command reports the data and returns 1.
