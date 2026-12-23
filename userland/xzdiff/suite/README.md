# xzdiff cases

The daily options are `-u -L -i -w -q`. See
[xzdiff(1)](https://manpages.debian.org/trixie/xz-utils/xzdiff.1.en.html).

The reference is XZ Utils 5.8.1 in the pinned Debian image. The cases run our
diff. Diagnostics about an input keep the reference's bytes, which begin with
`xz:` because xz writes them there.

The reference's message for a missing file holds a line number of its shell.
This command writes `cannot open FILE: REASON`, which the host tests (`cargo
test -p xzdiff`) cover. They also cover detached option values, options after
operands, and compressed data under a plain name, none of which the reference
takes.
