# bzcmp cases

The daily options are `-s -n -i -l`. See
[bzcmp(1)](https://manpages.debian.org/trixie/bzip2/bzcmp.1.en.html).

The reference is bzip2 1.0.8 in the pinned Debian image. The cases run our cmp.

A missing file is described on standard output with status 1, as the goldens
record. There is one exception. When the only operand is a bzip2 file and its
plain file is missing, cmp reports that file on standard error with status 2
(case `missing-plain`). bcapture leaves the usage text for a wrong number of
operands, which goes to standard output, to host tests.

The reference copies the second of two compressed files to a temporary file
with a random name, so no case prints that name, and none lists the differences
of two compressed files with `-l`, whose column width comes from that file.
This command writes no temporary file. The reference also fails on names with
spaces, on detached option values, and on a dash, and it returns the status of
cmp for damaged data, where this command returns 2. bzcmp shares bzdiff's code,
whose host tests are `cargo test -p bzdiff`.
