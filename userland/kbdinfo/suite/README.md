The reference looks for the console before anything else, so in the image, which
has no console, every case that gets past the options ends with "Couldn't get a
file descriptor referring to the console." or, for a -C device that is not one,
"Couldn't open" and its name.
The `no-args` case shows that a missing operand is reported before the lookup.

What kbdinfo does on a console was observed by running the reference in the same
image with its console requests answered by a stand-in console, a preloaded
library that answers from given tables and records each request, as Breenix's
docs/console/requests-capture.txt describes. The stand-in console cannot run
under btest or breplay, so the host tests in `src/lib.rs` hold what it recorded:

- the name printed for each display mode, keyboard mode, and Meta key mode, and
  nothing, with status 1, for a value outside those lists (the keyboard mode
  K_OFF is one);
- the lock flags on one line, from the current flags in the low three bits;
- a value that matches (status 0) or does not (status 1), in either case and
  without output, and operands after it ignored;
- an unknown first operand, and each refused request, with status 1.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`.
