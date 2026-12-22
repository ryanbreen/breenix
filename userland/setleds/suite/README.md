The image has no console, so every captured case reaches the reference's
first request, KDGKBLED on standard input, and ends there: "Unable to read
keyboard flags", status 71. That covers the order of the requests and the
refusal on a non-console for the query, a setting, -L, -D, and -v.

What setleds does on a console was observed by running the reference in the
same image with its console requests answered by a stand-in console, a
preloaded library that answers KDGKBLED, KDSKBLED, KDGETLED, and KDSETLED
from given values and records each request and its record, as Breenix's
docs/console/requests-capture.txt describes for kbd's other commands. The
host tests in `src/tests.rs` hold what it recorded:

- the reports, their labels, and their columns, for no mode, -F, -D, and -L;
- which requests each form sends and the values in them: a setting changes
  the current flags (-F, or no mode), the flags and the defaults (-D), or
  only the lights (-L); -L with no setting lets the lights follow the flags
  again (KDSETLED with 0xff);
- the Old and New lines of -v;
- the refusal of a non-console before any change, and the argument forms
  the reference takes and refuses.

The stand-in console cannot run under btest or breplay, so those cases are
host tests only.

Breenix serves KDGETLED and KDSETLED (K56) but not KDGKBLED or KDSKBLED.
There, -L works and the other forms report "Breenix does not provide
KDGKBLED yet"; bu-sys lifts that once the kernel answers the request.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`, with the command lines
the reference answers with its usage (an unrecognized argument).
