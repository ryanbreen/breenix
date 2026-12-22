# dump-acct cases

The daily options are `-r -R -n`. Full coverage adds `--byteswap --format
--ahz -h --version`. See [acct(5)](https://man7.org/linux/man-pages/man5/acct.5.html)
for the version 3 record. Breenix writes these records through K55.

The `acct` fixture holds hand-built version 3 records with the S, F, D,
and X flags, a nonzero exit, terminals shown as `pts/N`, `[MAJOR,MINOR]`,
and `__`, and a name with a control character, plus files that are
empty, shorter than a record, or end in a partial record. `stdin` reads
the records from standard input. `big-endian.pacct` holds the records the
reference wrote for `raw-swap`, with the ACCT_BYTEORDER bit set; the
`big-endian` cases show the reference reading them in that order and
copying them raw in the host's order, or the other with `--byteswap`. The
cases need no privilege, so they all run in the container.

`--debug` prints the reference's internal state and is not implemented.
With `--raw`, `--format` writes only version 3, the one Breenix writes; the
older formats are left out. An unknown long option warns and the
run goes on, as in the reference; host tests cover that, every field's
column, and `-n` stopping at its last record, before opening another file
or waiting on a FIFO that is still open.
