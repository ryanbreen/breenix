The reference looks for the console before anything else, so in the image, which
has no console, every case that gets past the options ends with "Couldn't get a
file descriptor referring to the console." or, for a -C device that is not one,
"Couldn't open" and its name.

What showconsolefont does on a console was observed by running the reference in the same
image with its console requests answered by a stand-in console, a preloaded
library that answers from given tables and records each request, as Breenix's
docs/console/requests-capture.txt describes. The stand-in console cannot run
under btest or breplay, so the host tests in `src/lib.rs` hold what it recorded:

- the size -i prints, with and without -v;
- the layout for 256, 512, and 100 glyphs: the number of columns and rows, the
  blanks between glyphs and groups, and the empty line after every eighth row.

The reference changes the console's Unicode map to print the glyphs, and puts it
back. showconsolefont does not touch the map: on Linux it prints the characters
the console takes as positions in the font (console_codes(4)), and on Breenix the
ones the map in use leads to each position.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`.
