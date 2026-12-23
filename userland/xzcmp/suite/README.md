# xzcmp cases

The daily options are `-s -n -i -l`. See
[xzcmp(1)](https://manpages.debian.org/trixie/xz-utils/xzcmp.1.en.html).

The reference is XZ Utils 5.8.1 in the pinned Debian image. The cases run our
cmp.

The reference's message for a missing file holds a line number of its shell.
This command writes `cannot open FILE: REASON`, which the host tests (`cargo
test -p xzdiff`) cover. They also cover detached option values, options after
operands, and compressed data under a plain name, none of which the reference
takes.

When cmp stops at the first difference, the reference does not notice damage
after it. This command checks both files to their end, reports the damage, and
returns 2, which `cargo test -p xzcmp` covers.
