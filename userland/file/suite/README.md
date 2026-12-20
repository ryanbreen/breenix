# file fixtures

Capture with `bcapture --linux userland/file/suite`, with the image ID in
`golden/ORACLE`. The reference is file 1:5.46-5. The sample files were built
from the specifications in [docs/file-formats.md](../../../docs/file-formats.md),
and not taken from another project's tests.

Do not run the reference with `-l`, `-c`, `-C`, or `-d`. Those options print its
database of patterns, which our code must not be based on.

## Where ours differs

These rows are manual:

- `own-answers`. The reference names only some paths of an interpreter. It calls
  `#!/usr/bin/sh` and `#!/usr/bin/env sh` "a /usr/bin/sh script" and "a sh script".
  Ours goes by the interpreter's own name in any directory, also after `env -S`.
  Ours shows the stored name of a gzip file that also has an extra field. HTML,
  JSON, and C source are text, and UTF-32 text, Java classes, and old Zstandard
  streams are data, because they are not among our formats.
- `refuse-*`. The formats are built in, so `-C`, `-c`, `-d`, `-l`, and `-m` are
  refused. `MAGIC` is ignored.
- `exclude-unknown`, `no-operand`, `bad-option`, and `ambiguous`. The reference
  prints its usage.
- `files-from-bad-option` and `files-from-refused`. As in the reference, lists that
  come before a wrong option are answered. The message is ours.
- `unreadable`. bcapture cannot copy a file without read permission. The
  expected lines match a separate run of the reference.

Other differences have no row:

- Formats outside the list are text or data. A document in a ZIP file, such as
  an EPUB file, is a ZIP file. Less common ELF machines are `*unknown arch*`.
- MIPS, SPARC, and m68k files have no architecture level. Exif data has no
  details.
- A truncated header gives no answer for its format. The reference prints the
  missing fields as zeros.
- The PDF header has to start the file. The page count comes from the root of
  the page tree, where the reference takes the first count.
- The fields of a cpio header need valid digits.
- A ZIP file that has only local headers is still a ZIP file. The reference can
  call it data.
- With `-e tar`, the reference adds fields of the first member.
- The word in `BuildID[...]` follows from the length alone, as in the reference. A
  linker can be given any bytes, so 8 of them are called `xxHash` by convention.
- `-k` puts the same words in the first answer as without it. The reference
  drops the kind of text from a script's first answer.
- `--extension` lists `gz/tgz` for gzip, where the reference adds names of other
  formats. It lists `zip` for ZIP files, which the reference does not. Directories
  and pipes give `???`.
- With `-z`, the messages for damaged data are our own. There is no Zstandard
  decoder, so the answer is an error, in the form that the reference uses when it
  cannot run `zstd`. The reference calls the outside of a ZIP file `data`, where
  ours names it (`uncompress-refused`).
- If the first 64 KiB end inside the first multibyte character, the text is still
  UTF-8.
- `bytes` is 7 MiB by default, as `file --help` says. file(1) says 1 MiB. A
  negative value counts as 0. An ELF file and the size at the end of a gzip file
  are read past the limit, as in the reference, which needs a little more than
  the ELF header to do so.
- `-s` describes a pipe. The reference fails.
- `-f` aligns a long list in parts, each of at most 1 MiB of names, and cuts a
  name after 8192 bytes.
