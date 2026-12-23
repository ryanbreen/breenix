# bzdiff cases

The daily options are `-u -L -i -w -q`. See
[bzdiff(1)](https://manpages.debian.org/trixie/bzip2/bzdiff.1.en.html).

The reference is bzip2 1.0.8 in the pinned Debian image. The cases run our
diff.

A missing file is described on standard output with status 1, as the goldens
record. There is one exception. When the only operand is a bzip2 file and its
plain file is missing, diff reports that file on standard error with status 2
(case `missing-plain`). bcapture leaves the usage text for a wrong number of
operands, which goes to standard output, to host tests.

The reference copies the second of two compressed files to a temporary file
with a random name, so no case prints that name. This command writes no
temporary file. The reference also fails on names with spaces, on detached
option values, and on a dash, and it returns the status of diff for damaged
data, where this command returns 2.

The host tests (`cargo test -p bzdiff`) cover all of these, with file names
that hold newlines, quotes, and shell commands.
