The image has no console. Without one, the reference's KDKBDREP query on
standard input fails, and it falls back to the keyboard controller through
/dev/port, which the image lacks: "Cannot open /dev/port: No such file or
directory", status 1. With -p it prints "Not supported" on standard output
and exits 1 instead. The captured cases cover those two ends for the
default setting, -r, -d, -s, the long options, and -p.

A Linux host that has /dev/port refuses it to an unprivileged account with
a different reason, so hosts.tsv declares the cases that reach /dev/port
unsupported on Linux. The -p case does not: it reports "Not supported"
before any fallback, so it runs on every host.

What kbdrate does on a console was observed by running the reference in the
same image with KDKBDREP answered by a stand-in console, a preloaded library
that answers from given values and records each request and its record, as
Breenix's docs/console/requests-capture.txt describes. The host tests in
`src/tests.rs` hold what it recorded:

- the query (both fields -1) before anything else, the report of the old
  setting even with -s, the setting sent, the query after it, and the
  "Typematic Rate set to" line;
- the -p report;
- how -r and -d are read (as strtod(3) and atoi(3) read them) and the period
  sent for a rate;
- the refusal of the setting, and the usage errors.

The stand-in console cannot run under btest or breplay, so those cases are
host tests only. kbdrate does not program the keyboard controller: when
/dev/port opens it says so and exits 1.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`, with the command lines
the reference answers with its usage (an unrecognized option and -r without its rate).
