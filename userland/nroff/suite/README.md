# nroff cases

The daily options are `-m -c -T -r -t`. Full coverage adds `-b -C -d -e -E -h -i -k -K -M
-n -o -p -P -q -R -s -S -U -v -V -w -W -z --help`. See
[nroff(1)](https://manpages.debian.org/trixie/groff-base/nroff.1.en.html),
[groff(7)](https://manpages.debian.org/trixie/groff-base/groff.7.en.html), and
[groff_man(7)](https://manpages.debian.org/trixie/groff-base/groff_man.7.en.html).

The reference is groff 1.23.0's nroff, which runs groff, troff, and grotty. Our nroff
does all of their work, and keeps their diagnostics' form as the goldens record it:
`troff:FILE:LINE: ` before a message about the document, `an.tmac:FILE:LINE: ` before
one from the manual-page macros, and `troff: fatal error: ` for a file that cannot
be read.

The inputs are ours. The cases named `man-` use the manual-page macros, and
the others the requests and escapes of roff(7).

These differ on purpose, and no case records them:

- `-V` does not show the reference's own PATH before the command;
- pages that use the mdoc(7) macros are not supported, and are reported;
- `.pso`, `.sy`, `.open`, `.opena`, and `.pi` are always refused;
- `.HP` just after a heading adds no blank lines;
- a `.TP` just before a heading does not take the heading as its tag;
- text at the end of a very long page is never cut off.

The host tests (`cargo test -p nroff`) cover `-V`, a preprocessor that is missing or not
needed, the refusals, the line that declares a character set, and the usage, help, and version output, which bcapture does
not record.
