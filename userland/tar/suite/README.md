# Tar options and reference cases

**Daily 10/10, full 128/150** after part 2 of the remaining options.
[REMAINING.md](REMAINING.md) records the stage 3 baseline of 94, the 15
additions in part 1, the 19 in part 2, the 18 left, and four uncounted refusals.

## Archive reads and extraction

See [GNU tar 1.35, Multiple Members with the Same Name](https://www.gnu.org/software/tar/manual/tar.pdf#page=74),
[Starting File, Same Order, and Backups](https://www.gnu.org/software/tar/manual/tar.pdf#page=93),
[the option summary](https://www.gnu.org/software/tar/manual/tar.pdf#page=46),
and [tar(1)](https://man7.org/linux/man-pages/man1/tar.1.html).

Capture the part 2 rows with `bcapture --linux`. Use `command` for the
ordered requests, the starting name, the directory cases, and the child
commands. The `start-at` capture returns just `src/A.txt`. Adding `member`
as the next operand also returns it. A missing start leaves both names
unmatched. Use `joined` for selecting and deleting the second copy,
`cross-slash` for wildcard occurrences and omitted directories,
`compare-data` for ownership, and `x-list` for disabled attributes.

The seek cases use one-block records. For `big`, change the GNU member
size to 2048, recompute the checksum, and keep seven blocks. The Linux
reader reports three checkpoints with seeking and seven without it.
The five-byte member in `edit` needs four checkpoints even with seeking.
For `restricted`, answer the second volume prompt with `!` and then
`n two`. The reference rejects the shell and reads the second volume.

The backup cases use `unpack-gnu` and compare both names after replacement.
The output archive case uses the `edit` fixture. Run the four tests
`test_command_reset`, `test_container_boundary`, `test_backup_bytes`, and
`test_restore_reset` in `extraction.py` on Linux for variable process IDs,
directory boundaries, native suffix bytes, and live timestamps.

## Local archive names and input selection

See [GNU tar 1.35, chapter 6](https://www.gnu.org/software/tar/manual/tar.pdf#page=113)
and [tar(1), Local file selection](https://man7.org/linux/man-pages/man1/tar.1.html).
Capture with the Linux driver and cross-decoder below. Use the existing
`native` archive as input for `escaped-name`. The extraction tree checks
the raw name after octal decoding. The `colon-name` tree checks the local
archive bytes with the option after the path.

The `nul-names` and `literal-lines` captures switch back to an ordinary
list containing a name with two spaces on either side. GNU tar 1.35
preserves those spaces in the missing-file diagnostic and writes the
earlier members. The `list-reset` capture checks the return to option
handling and escape decoding. The `argv-names` case changes decoding
between a plain operand and an added file. To probe octal escapes, use
the same fixture with `a\056bak`, `a\0zzz`, and `a\400`. The recorded
names are `a.bak`, `a`, and `a`. Adding `--no-wildcards` before
`--exclude-backups` still excludes `a~`.

For incremental selection, add `-G` to either tag case and omit `plain`.
The retained directory has N entries for the marker and the other file.
Run `python3 userland/tar/metadata.py PATH_TO_BUILT_TAR Metadata.test_hard_dereference`
on Linux to check that a second name for one inode can be read independently.

## Creation metadata

Group (h) covers 12 options, 11 new since group (c). Count `--owner`, `--group`, `--mode`,
`--mtime`, `--sort`, `--pax-option`, `--clamp-mtime`, `--label`, `--remove-files`,
`--atime-preserve`, `--hole-detection`, and `--sparse-version`. The short
spelling of the volume label shares its count. Stage 1 used numeric IDs,
whole seconds, and name sorting for fixed output without counting these
options. The five refusal cases remain outside the counts.

See [GNU tar 1.35, Overriding File Metadata](https://www.gnu.org/software/tar/manual/tar.pdf#page=80),
[Extended Header Keywords](https://www.gnu.org/software/tar/manual/tar.pdf#page=160),
[Volume Labels](https://www.gnu.org/software/tar/manual/tar.pdf#page=192),
and [Sparse Formats](https://www.gnu.org/software/tar/manual/tar.pdf#page=222).
Use the cross-decoder below for the six archive-member cases. The removal
case records both the archive and the missing source directory.

For #3956, capture each sparse input with `bcapture --linux`. Create
`pad` with 36 blocks of 512 bytes of A and `member` with the four bytes
DATA, mode 0644. Use `-cf - -b1 --checkpoint=32`, the single argument
`--checkpoint-action=exec=truncate -s 65536 member`, and
`--owner=0 --group=0 --numeric-owner --mtime=@946684800`. Add
`--format=gnu -S` or `--format=pax --pax-option=delete=atime,delete=ctime`
with `--sparse-version=0.0`, `0.1`, or `1.0`. Finish with
`--hole-detection=raw pad member`. The checkpoint extends the file before
tar examines it. Drop the first 37 blocks (pad and its header).
Run `python3 userland/tar/metadata.py PATH_TO_BUILT_TAR` to compare the
layouts, validate the variable process ID and checksum fields, and check
source retention on filter failure.

For `interleave`, capture `sample` using `-cf - --format=pax` and
`--pax-option=uid=11,gid=22,uname:=project` or `--pax-option=uid=11,gid=22`
before `member`. Place the two global headers and their records on
either side of the local extension from `fraction`. Append the member
header and data from `fraction` twice, followed by 1,024 NUL bytes. The local
time applies only to the first member. The command overrides the UID
of both. The label and path checks reuse `label-gnu` and `fraction`.

## Volumes

Group (c) adds five options. Count `-M` (`--multi-volume`), `-L` (`--tape-length`),
`-F` (`--info-script` and `--new-volume-script`), `--volno-file`, and
`-V` (`--label`). Group (h) shares the last spelling. Count it once.
`volume-suffix` checks the previously counted `--no-auto-compress` (#3956).

See [GNU tar 1.35, sections 9.6 and 9.7](https://www.gnu.org/software/tar/manual/tar.pdf#page=188)
and [tar(1), Device selection and switching](https://man7.org/linux/man-pages/man1/tar.1.html).
To reproduce `volumes`, use `bcapture --linux` with `volume-data` and
`-c -b4 -L4 --numeric-owner --owner=0 --group=0 --mtime=@946684800 -fa
-F 'cat a; echo /dev/stdout >&$TAR_FD' --format=gnu -Vset member`.
Split stdout at byte 4096. The label time uses the creation clock.
The second tape begins with V, then M with offset 3072 and 693 bytes left.
The unlabeled `volume-write` compares both files and the updated counter.
`volume-cross` gives the cross-decoder a set that fits on one volume.

For the pax layout probe, add a 4100-byte file named `tail` filled with x,
use `--format=pax --pax-option=delete=atime,delete=ctime`, and change the
script to `cat "$TAR_ARCHIVE"; echo v$TAR_VOLUME >&$TAR_FD`. Archive `member`
and `tail`. The second volume starts with a global record containing the
label, filename, remaining size, and offset, then `./GNUFileParts/member.2`.
With default pax times, a 32,881-byte member, a label, and 10 KiB volumes,
the reference adds a local header with atime and ctime set to 0 before
each part. The fifth volume resumes at byte 30,720 (`test_pax_parts`).

Run `python3 userland/tar/volumes.py PATH_TO_BUILT_TAR` on a Linux host for
scripted and interactive changes, byte names, damaged continuations,
directory inventories, and counter collisions.

## Extended attributes

Group (i) adds `--xattrs`, `--xattrs-include`, and `--xattrs-exclude`.
See [GNU tar 1.35, section 4.3.2](https://www.gnu.org/software/tar/manual/tar.pdf#page=82)
and [xattr(7)](https://man7.org/linux/man-pages/man7/xattr.7.html).

The read fixtures use the first two blocks of the pax golden with
length-prefixed `SCHILY.xattr.` records and a second empty member.
`x-global` puts a global attribute before a local record with the same
key (#3956). GNU tar lists the local value on the first member and
neither value on the second. `x-escaped` uses a single member and
checks the escapes for equals and percent. `x-create` cross-decodes
a fixed-metadata file without attributes. `x-restore` checks the output
tree, including the member's timestamp. `x-refused` uses two unsupported
`none.*` names on a file and a directory. The four warnings leave the
exit status, modes, timestamps, and a later hard link intact.
`x-unsupported` archives the procfs directory and its version file.
Like ext2, procfs lacks an attribute backend. Both members must be written.

Run `python3 userland/tar/xattrs.py PATH_TO_BUILT_TAR` on a host with
writable user attributes. The tree format omits xattrs, so these checks
read back values, inspect the encoded records, and check the destination
of a pre-existing symlink.

## Blocking

Group (g) adds four options. Count `-b` (`--blocking-factor`),
`--record-size`, `-B` (`--read-full-records`), and `-i` (`--ignore-zeros`).
The plan lists both spellings of `-B`. They share one count.

See [GNU tar, Reading Full Records and Ignoring Blocks of Zeros](https://www.gnu.org/software/tar/manual/tar.pdf#page=85),
[Blocking Factor](https://www.gnu.org/software/tar/manual/tar.pdf#page=179),
and [tar(1), Size suffixes](https://man7.org/linux/man-pages/man1/tar.1.html).

The two creation cases use the cross-decoder below. For the read and
delete fixtures, take the first four blocks of the `gnu` golden.
`partial` keeps just the header. `i-tail` adds the byte x. `joined` appends
the first three blocks of `gnu` (#3956), and `del-first` appends the first four
blocks of `native.in`. `full-extract` joins those three GNU blocks to the
native blocks and checks both
files. `i-damage` separates two copies of the four blocks with a block
of 0x01 and two blocks of 0x00. Ignoring zeros must still report the bad header.

## Incremental archives

Group (b) adds `-g` (`--listed-incremental`) and `-G` (`--incremental`).
See [GNU tar 1.35, Incremental Dumps](https://www.gnu.org/software/tar/manual/tar.pdf#page=98)
and [Snapshot Files and Dumpdir](https://www.gnu.org/software/tar/manual/tar.pdf#page=226).
Snapshots use the backup start time. Format 2 has a separate record
terminator after the dumpdir terminator. A capture with the last byte
removed reported a missing record terminator.

For the six listing and restore inputs, capture the `start` fixture with
`bcapture --linux` and `-cf - --owner=0 --group=0 --mtime=@946684800
--numeric-owner d`. Prepend `-g snap` for `inc-*`, `-G --format=pax` for
`pax-*`, and `-G` for `plain-*`. These archives carry variable access
and change times. The `stale` fixture checks which names survive extraction.

`paxdet` fixes the timestamps for a byte comparison. To reproduce the
additional decode check on `inc-cross`, copy that case to a separate
one-case suite, name its `inc-tree` fixture `archive-member` in the manifest
and on disk, and run `bcapture --linux --cross-decode tar` there. The
reference extracts `member` after both directory records.

Run `python3 userland/tar/incremental.py PATH_TO_BUILT_TAR` on a Linux
host with a temporary filesystem that accepts non-UTF-8 filenames.
It exercises successive levels, old snapshots, failed writes, renames,
type changes, and malformed dumpdirs.

## Extraction policy

Group (e) adds 13 options to the previous 56. Count the short and long
spellings of an option once.

- `-k`, `--keep-newer-files`, `--skip-old-files`, and `--overwrite`
- `-U` (`--unlink-first`), `--recursive-unlink`, and `--no-overwrite-dir`
- `--same-owner`, `--no-same-permissions`, `--delay-directory-restore`, and `-m`
- `-O` and `--to-command`

See [GNU tar 1.35, section 4.4.2](https://www.gnu.org/software/tar/manual/tar.pdf#page=87)
and [tar(1), Output stream selection](https://man7.org/linux/man-pages/man1/tar.1.html).
The Linux captures use the existing GNU member, selection, and native
name inputs. The interleaved archives splice whole header and data
blocks before two zero blocks. The mask and failed replacement inputs
change the ustar mode or name and recompute the checksum.

Run `python3 userland/tar/extraction.py PATH_TO_BUILT_TAR` for checks
that use open descriptors, outside links, live times, or child IDs.
The privileged owner probe sets the stored UID and GID to octal 42 and
43, sets both names to the local superuser account, and recomputes the
checksum. With `--same-owner` the Linux tree records the local IDs.

## Selection and names

Stage 3 group (d) adds 15 options. Count each once.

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

## Progress and output

Stage 3 group (f) adds eight options. Count `--checkpoint`, `--totals`, `--index-file`, `-R`,
`--show-transformed-names`, `--utc`, `--full-time`, and `-w`.

## Archive operations

Stage 3 group (a) adds six operations. Count `-r`, `-u`, `-A`, `-d`, `--delete`, and `--test-label`
once each. The long forms of the short options are aliases.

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
