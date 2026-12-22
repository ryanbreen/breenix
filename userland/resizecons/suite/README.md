kbd builds resizecons for x86 only, so the reference runs in the amd64 image
that `tools/bcapture/resizecons.Dockerfile` builds (kbd 2.7.1-2, as in the
arm64 image the other kbd suites use), emulated on an arm64 host. Capture
with DOCKER_DEFAULT_PLATFORM=linux/amd64 so Docker does not add a platform
warning to standard error.

The captured cases cover how the operands are read: a size split at the
first x, two operands as columns and rows, each read as atoi(3) reads it,
and the columns checked before the rows. The reference names itself twice
in these messages, and resizecons keeps the words.

A size that passes those checks takes different paths by host. Elsewhere the
reference, like resizecons, then needs a videomode file of that name in the
current directory ("cannot find videomode file 80x25"); on Breenix,
resizecons sends VT_RESIZE without one. Those cases would differ between the
hosts and the guest, so they are host tests in `src/tests.rs`, as are the
VT_RESIZE request and its refusal, and -lines.

With a videomode file present, the reference in the image opened standard
input, made the KDGKBTYPE, TIOCGWINSZ, and VT_GETSTATE requests, and stopped
at "cannot get I/O permissions." It never accepted -lines: kbd 2.7.1
reported "invalid columns number 0" for every -lines it was given.
resizecons follows resizecons(8) instead and keeps the columns the console
has. It asks the console that is standard input for them, and without one
the columns are 0, so the captured lines-unlisted case (`-lines 99` with no
console) gets the reference's words. On a console, -lines and its refusal
of a row count the usage does not list are host tests in `src/tests.rs`.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`, with the command lines
the reference answers with its usage (`80`).
