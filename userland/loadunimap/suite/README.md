The reference looks for the console before anything else, so in the image, which
has no console, every case that gets past the options ends with "Couldn't get a
file descriptor referring to the console." or, for a -C device that is not one,
"Couldn't open" and its name.
The `save` cases show that no file is written then.

What loadunimap does on a console was observed by running the reference in the same
image with its console requests answered by a stand-in console, a preloaded
library that answers from given tables and records each request, as Breenix's
docs/console/requests-capture.txt describes. The stand-in console cannot run
under btest or breplay, so the host tests in `src/tests.rs` hold what it recorded:

- the pairs loaded for lines of single characters, ranges, and idem, for a range
  of glyphs with one character, and for a last line without a newline;
- text that is not understood, reported and ignored, and an empty map, which is
  not loaded, with status 0;
- a glyph number past 511, a bad range, ranges of different lengths, and a line
  that does not start with a number, each with status 65 and nothing loaded;
- -o, which writes the map in use before the new one is looked for, and a file
  it cannot write (65), after which nothing is loaded;
- a missing map (66), and refused requests (1).

The reference loads a character that two lines name twice, and the console keeps
the last. Breenix's PIO_UNIMAP refuses a map with a character in it twice, so
loadunimap sends only the last, in order of character. After "not loading empty
unimap" the reference adds a line about an option -f, which it does not take;
ours leaves that out.

The reference's own messages carry its source location, as in "ERROR
loadunimap.c:236 parseline:"; loadunimap's leave it out.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`.
