# lastcomm cases

The daily options are `-f --user --command --tty -p --pid`. Full coverage
adds `--forwards --strict-match --print-controls --ahz -h -V`.
See [lastcomm(1)](https://man7.org/linux/man-pages/man1/lastcomm.1.html)
and [acct(5)](https://man7.org/linux/man-pages/man5/acct.5.html).

The cases read the `acct` fixture, the same records the dump-acct suite
uses, and `stdin` reads them from standard input, which lists them first
record first. User names come from the pinned image's `/etc/passwd`.
The reference crashes on a file that ends in a partial record, so the suite
has no case for one; lastcomm drops the partial tail, and the bu-acct tests
cover that. `--debug` prints the reference's internal state and is not
implemented. Host tests cover the selection rules with and without
`--strict-match`, the paging columns, and missing files.
