# Tar options and reference cases

The board's daily ten are `-c`, `-x`, `-t`, `-f`, `-v`, `-C`, `-z`, `-j`, `-J`, and `-a`.
The plan also includes `-p`, `--numeric-owner`, `--strip-components`, `--exclude`,
`-T`, `-X`, `--transform`, and `-S`. For the full count, retain stage 1's
16 and add the four daily filters, `--lzma`, `-Z`, `-I`, `--lzip`, `--lzop`,
`--zstd`, and `--no-auto-compress`. Count aliases once. The ACL, SELinux,
and remote archive refusals earn no credit.

Stage 3 group (a) adds six operations to stage 2's 27. Count `-r`, `-u`, `-A`, `-d`, `--delete`, and `--test-label`
once each. The long forms of the short options are aliases.

Group (f) adds eight options to those 33 for **41/150 full** and
**10/10 daily**. Count `--checkpoint`, `--totals`, `--index-file`, `-R`,
`--show-transformed-names`, `--utc`, `--full-time`, and `-w`.

## Archive operations

The edit fixtures use the first four blocks of the existing gnu or
ustar golden, including the two end blocks. Their output trees check
the resulting archive bytes and record padding. The compare-data
input sets both owner fields to octal 7654321 and recalculates the
ustar checksum to exercise both differences independently of the
fixture owner's IDs. The delete-native input places the first member
of native.in before the gnu golden. The reference decoder must
recover the surviving file.

The label inputs come from `bcapture --linux` creation with the sample
fixture, `-cf - --label=build-42 --owner=0 --group=0 --numeric-owner --mtime=@946684800`,
and `--format=gnu` or `--format=pax` (miss-label).
Run `python3 userland/tar/operations.py PATH_TO_BUILT_TAR` for edits
involving multiple invocations, sparse data, links, and damaged headers.
See the [GNU tar manual, sections 4.2 and 9](https://www.gnu.org/software/tar/manual/tar.pdf#page=73).

## Reference cases

Run `bcapture --linux --cross-decode tar userland/tar/suite`. The
`archive-member` cases require the exact reference archive. For
`compressed-member`, the reference extracts the file from the Breenix
archive and compares it to the fixture. The argument identifying the
compressor must be a separate word.

The progress cases use GNU tar 1.35 through the Linux capture driver.
`fraction` reads a pax archive captured from `sample` with
`-cf - --format=pax --pax-option=delete=atime,delete=ctime --numeric-owner
--mtime=@946684800.1234 --owner=0 --group=0 member`. `eof` stops after the
first two blocks of `list`. `bad-header` supplies a block of 0x01 bytes
followed by three blocks of 0x00. The prompt cases use standard input for
answers and compare the extracted tree on acceptance and refusal.

Run `python3 userland/tar/progress.py PATH_TO_BUILT_TAR` for the variable
transfer rate, on-demand totals, and byte-oriented index output.
See the [GNU tar manual, chapters 3 and 6](https://www.gnu.org/software/tar/manual/tar.pdf#page=60).

The compressed input samples come from separate `bcapture --linux`
creation cases with the same file and fixed metadata as `create-gzip`.
Replace `-z` with `-j`, `-J`, `-Z`, or `-I 'xz --format=lzma'` as appropriate.
The last form forces a legacy stream. The two named inputs also use
these xz and compress samples. The pinned tar version is in ORACLE.

Run `python3 userland/tar/filters.py PATH_TO_BUILT_TAR` for suffix selection,
signature precedence, invalid trailers, and PATH handling. The probes
give the command a private PATH. The filter stand-ins record arguments
and forward data without interpreting it.

## Interface

See [GNU tar 1.35, section 8.1.1](https://www.gnu.org/software/tar/manual/tar.pdf#page=149)
and [tar(1), Compression options](https://man7.org/linux/man-pages/man1/tar.1.html).
