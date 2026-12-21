# Cases from outside sources

`cve.py` holds cases that replay published security advisories against the
userland commands. Each case is written in our own words from the advisory's
public description. No fix, patch, or exploit code was read.

A case states the safe outcome by hand. It is not a capture of the reference
program, which can have the same flaw. Each case is in the suite of the
command it tests, its ID starts with `cve-`, and its source is `manual`. The one
exception is a case whose pinned reference gives the same safe result when it
is captured. The table marks that case `source="gnu"`, and the suite's ORACLE
file records the capture.

```sh
python3 tests/outside/cve.py          # check that the files match the table
python3 tests/outside/cve.py --write  # rewrite them after a change to it
```

Do not edit the `cve-` rows, fixtures, inputs, or goldens in a suite. Change the
table and write them again. The table writes its rows as one block and replaces
that block where it stands. Hand-written cases may come before or after it, but
not between its rows. `hostile.py` builds the damaged archives and streams
from the published format descriptions. The replies that the `wget` cases
receive are in `userland/crates/bu-fixture/src/peer/advisory.rs`.

`SOURCES.tsv` maps each case to its advisory. A value in `expected-failure` is
the issue for a case that fails. With `breenix` before it, the case fails only
on Breenix and must pass on the other hosts. `-` means that the case must pass.
The runners do not read this column, so they still report such a case as failed.

An escape aims at `outside/victim`. That file is in the case's own directory but
outside the extraction directory, so the recorded tree shows whether it changed.

[safer-than-gnu.tsv](../../docs/portable/safer-than-gnu.tsv) lists the places
where a command is deliberately stricter than the reference program, with the case
that shows each one. The release page prints that list.
