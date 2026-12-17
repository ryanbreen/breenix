# Tar selection and names

Stage 3 group (d) adds 15 options to stage 2's 27. The board count is
**daily 10/10, full 42/150**. Count the following options once each.

- `--wildcards`, `--no-wildcards`, `--wildcards-match-slash`, and `--no-wildcards-match-slash`
- `--anchored`, `--no-anchored`, `--ignore-case`, and `--no-ignore-case`
- `--recursion`, `--no-recursion`, and `--one-file-system`
- `-N` (also `--newer` and `--after-date`)
- `--exclude-vcs`, `--exclude-caches`, and `--exclude-tag`

See [GNU tar 1.35, chapter 6](https://www.gnu.org/software/tar/manual/tar.pdf#page=116)
and [tar(1), Local file selection](https://man7.org/linux/man-pages/man1/tar.1.html).
The `cross-slash` and `component` captures distinguish explicit wildcard
matching from matching confined to one component. The `walk` capture
distinguishes `.hgtags` from `.hgrags`. The `stamp` and `date-limit` cases
compare the same archive against its exact timestamp and a later fraction.

To regenerate the selection archive, capture the `selection` fixture with
`bcapture --linux` and arguments `-cf - --owner=0 --group=0 --numeric-owner
--mtime=@946684800 --sort=name src`. Use its output as stdin for the new
read cases except `native-pattern`, which uses the existing `native` input.
The `changed` case uses the cross-decoder below. The file's mtime predates
the cutoff, but its status changes when the fixture is created.

## Stage 2

The board's daily ten are `-c`, `-x`, `-t`, `-f`, `-v`, `-C`, `-z`, `-j`, `-J`, and `-a`.
The plan also includes `-p`, `--numeric-owner`, `--strip-components`, `--exclude`,
`-T`, `-X`, `--transform`, and `-S`. For the full count, retain stage 1's
16 and add the four daily filters, `--lzma`, `-Z`, `-I`, `--lzip`, `--lzop`,
`--zstd`, and `--no-auto-compress`. Count aliases once. The ACL, SELinux,
and remote archive refusals earn no credit.

## Reference cases

Run `bcapture --linux --cross-decode tar userland/tar/suite`. The
`archive-member` cases require the exact reference archive. For
`compressed-member`, the reference extracts the file from the Breenix
archive and compares it to the fixture. The argument identifying the
compressor must be a separate word.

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
