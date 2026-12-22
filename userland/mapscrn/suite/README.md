The reference looks for the console before it reads the map file, so in
the image, which has no console, every case that gets past the options ends
with "Couldn't get a file descriptor referring to the console." or, for -C
/dev/null, "Couldn't open /dev/null". The captured cases cover that order
for no operand, a map, a missing map, -o, and an extra operand.

The reference lists -v in its usage and manual page but refuses it as an
invalid option, and mapscrn refuses it too.

What mapscrn does on a console was observed by running the reference in the
same image with its console requests answered by a stand-in console, a
preloaded library that answers GIO_SCRNMAP and GIO_UNISCRNMAP from given
tables and records each request and its record, as Breenix's
docs/console/requests-capture.txt describes. The host tests in
`src/tests.rs` hold what it recorded:

- a 256-byte file loaded as a direct map (PIO_SCRNMAP) and a 512-byte file
  as a Unicode map (PIO_UNISCRNMAP); 255 and 257 NUL bytes read as text,
  which leaves the direct map unchanged;
- text maps in each value form (decimal, octal, hexadecimal, quoted
  characters, UTF-8 ones included, and U+ values), with comments, tabs, a line
  of one column (skipped, even "0x41,0x42"), and a third column (ignored);
- the switch to a Unicode map for a U+ value or one over 255, with the
  other bytes at U+F000 plus the byte. mapscrn(8) allows U+ in either
  column, so an index written U+ (below U+0100) names its byte and selects
  the Unicode map too; that form was not among the observations;
- -o saving the direct map, or the Unicode map when it holds values outside
  U+F000 to U+F0FF, and the direct map with a message when GIO_UNISCRNMAP is
  refused (status 0);
- the refusals: a missing file (65), an unreadable line (1), a file -o
  cannot write (65), and a refused load (1).

The reference's own messages carry its source location, as in "ERROR
mapscrn.c:134 readnewmapfromfile:"; mapscrn's leave it out. The stand-in
console cannot run under btest or breplay, so those cases are host tests
only.

Breenix serves GIO_SCRNMAP and PIO_SCRNMAP (K59) but not the Unicode map
requests, which bu-sys reports as not provided yet until the kernel answers
them.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`, with the command lines
the reference answers with its usage (-v and an unrecognized option).
