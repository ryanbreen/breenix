# sa cases

The daily options are `-a -c -m -u -n -r -s -i -l`. Full coverage adds the
other sorts and columns, `-v -f`, `--group-summary`, `--separate-forks`,
`--ahz`, the `--other-*-file` options, and `-h -V`.
See [sa(8)](https://man7.org/linux/man-pages/man8/sa.8.html) and
[acct(5)](https://man7.org/linux/man-pages/man5/acct.5.html).

The cases read the `acct` fixture and its summary files. The `-s` cases
compare the user summary file the merge writes, byte for byte. The
reference leaves seven padding bytes of each command summary row
uninitialized, so the suite does not compare that file; a host test checks
its merged counts and doubles bit for bit against the reference's. `junk-yes` and `junk-no` answer the `-v`
prompts from standard input.

The suite has no case for sa's fatal argument errors (extra operands, a
bad `--ahz` or `-v`, and the report conflicts). The reference writes them
to standard output after its own path (`/usr/sbin/sa:` in the pinned
image), which bcapture records as it is and no other install can match;
sa writes them to standard output too, as `sa: ...`, and a host test
covers each. `--debug` prints the reference's internal state and is not
implemented. Host tests also cover merging into the summary rows, a merge
that cannot read or replace a summary file (it exits 1 and changes
neither), the forked flag byte, the prompt order, and the cpu-storage
integral.
