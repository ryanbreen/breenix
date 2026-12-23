# objdump fixtures

The Linux image and binutils version are recorded in `golden/ORACLE`.

The inputs of the `kinds`, `lines`, `split`, `formats`, `isa`, `gnu`, `debuglink`,
`mixed`, and `headless` fixtures come from the files in `sources/`, which were written for these suites. The pinned image built them:
`build.sh` ran there through `bcapture --linux`, with the other files beside it, and
the results were copied as bytes. The suites of nm, strip, objcopy, and readelf use the
same results. A new build gives the same bytes, except for the date of the symbol index
in `dated.a`.

- `kinds.s` has one symbol, section, or relocation of each common kind. `plain.o` is the
  same file with ASCII names only.
- `lines.c` gives debugging data, an inlined call, and a procedure linkage table.
- `split.c` gives split debugging data, CTF, SFrame, and the sections of an object for
  link-time optimization.
- `stabs.s` has a few stabs.
- `isa.s` has one word for each A64 mnemonic, and several for the instructions with the
  most operand forms. The words were picked at random from those that the reference
  could name, without SVE and SME, of which objdump decodes two groups only.

The `sources` in `lines.json` are older than the objects, because the reference warns
about a source file that is newer.

`no-links-lines` shows that `-WN` does not keep `-l` from the file that a debugging
link names. It limits the DWARF reports only.

No captured case holds these options:

- `--help`, `--version`, and `--info` print our own text. `tests/messages.rs` runs them.
- `-P` (`--private`) has no report for ELF files.
- `-WD` and `-WE` are not options of the pinned reference, which was built without
  debuginfod.
