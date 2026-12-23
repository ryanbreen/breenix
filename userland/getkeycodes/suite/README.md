The reference looks for the console before anything else, so in the image, which
has no console, every case that gets past the options ends with "Couldn't get a
file descriptor referring to the console." or, for a -C device that is not one,
"Couldn't open" and its name.
Operands are ignored.

What getkeycodes does on a console was observed by running the reference in the same
image with its console requests answered by a stand-in console, a preloaded
library that answers from given tables and records each request, as Breenix's
docs/console/requests-capture.txt describes. The stand-in console cannot run
under btest or breplay, so the host tests in `src/lib.rs` hold what it recorded:

- the whole table when keycodes differ from their scancodes from 5 on, and its
  first rows when they differ from 1, 2, and 88 on;
- a dash for each refused scancode, and the fixed range counted as its own
  numbers when the console refuses every one.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`.
