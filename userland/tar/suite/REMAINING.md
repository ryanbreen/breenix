# Tar coverage after stage 3

The gnu-userland tar item specifies 150 full options and gives a daily
invocation, without a full roster. The P5 plan §3 assigns groups, and
[the suite notes](README.md) account for 94. This is our reconstruction
of the remaining 56 at the end of stage 3, using the option headings in
[tar(1)](https://man7.org/linux/man-pages/man1/tar.1.html) and the
[GNU tar manual](https://www.gnu.org/software/tar/manual/tar.pdf).

Count each operation or setting once, including distinct negative options.
Group short forms and synonyms together. In particular, `--old-archive`
(also `--portability`) and `--posix` select values of `--format`, and
`-o` selects an existing setting according to the operation. Exclude
generic help, usage, and version output. Count `--show-defaults` separately.
Stage 1's 16 include `--format` and `-P` alongside its 14 plan options.
A remote file specification is an operand, not another option.

## Part 1 · local names and input selection

The following 15 additions bring tar to **daily 10/10, full 109/150**.

- `--add-file` — Implement a single operand even when it starts with a dash.
- `--null` — Implement NUL-separated literal file lists.
- `--no-null` — Implement a return to newline parsing.
- `--verbatim-files-from` — Implement literal lines including spaces and dashes.
- `--no-verbatim-files-from` — Implement ordinary file-list parsing again.
- `--unquote` — Implement backslash decoding in names.
- `--no-unquote` — Implement literal backslashes.
- `--exclude-backups` — Implement backup and lock name patterns.
- `--exclude-caches-under` — Implement keeping only the marked directory.
- `--exclude-caches-all` — Implement omitting the marked directory too. <!-- claim-lint:ok: option name in userland/tar/suite/manifest.json (tag-under) -->
- `--exclude-tag-under` — Implement keeping only the directory with a named tag.
- `--exclude-tag-all` — Implement omitting that directory and its contents. <!-- claim-lint:ok: option name in userland/tar/suite/manifest.json (cache-under) -->
- `--newer-mtime` — Implement selection by data modification time alone.
- `--hard-dereference` — Implement independent data for each hard link.
- `--force-local` — Implement local archive paths with colons.

## Part 2 · archive reads and extraction

These 19 additions bring tar to **daily 10/10, full 128/150**.
Count `-K` with `--starting-file`, and count `-s` and `--preserve-order`
with `--same-order`.

- `--seek` — Implement requesting seek-based skipping.
- `--no-seek` — Implement forcing sequential reads.
- `--starting-file` — Implement starting at a given member.
- `--same-order` — Implement ordered member requests.
- `--occurrence` — Implement selecting a numbered copy of a member.
- `--backup` — Implement saving replaced files and output archives.
- `--suffix` — Implement choosing the backup suffix.
- `--keep-directory-symlink` — Implement retaining links only when traversal stays inside the target.
- `--one-top-level` — Implement a containing extraction directory.
- `--overwrite-dir` — Implement replacing directory metadata.
- `--no-delay-directory-restore` — Implement cancelling deferred restoration.
- `--no-same-owner` — Implement leaving ownership local.
- `--no-xattrs` — Implement disabling attribute processing.
- `--no-acls` — Implement explicitly leaving ACL processing disabled.
- `--no-selinux` — Implement explicitly leaving context processing disabled.
- `--ignore-command-error` — Implement ignoring child exit failures.
- `--no-ignore-command-error` — Implement restoring child status checks.
- `--restrict` — Implement disabling the volume prompt shell.
- `--show-omitted-dirs` — Implement reporting skipped directories.

## Part 3 · creation, snapshots, verification, and reporting

These 18 additions bring tar to **daily 10/10, full 146/150**.
Count `-h` with `--dereference`, `-l` with `--check-links`, and
`-W` with `--verify`. The four refusals below account for the gap.

- `--exclude-ignore` — Implement per-directory ignore patterns.
- `--exclude-ignore-recursive` — Implement inherited ignore patterns.
- `--exclude-vcs-ignores` — Implement version control ignore files.
- `--dereference` — Implement following symlinks on input with cycle detection.
- `--check-links` — Implement incomplete hard link set warnings.
- `--ignore-failed-read` — Implement nonfatal source read errors.
- `--owner-map` — Implement user translation tables.
- `--group-map` — Implement group translation tables.
- `--check-device` — Implement restoring snapshot device comparison.
- `--no-check-device` — Implement ignoring snapshot device changes.
- `--level` — Implement forcing a full snapshot at level 0.
- `--verify` — Implement readback on seekable archives.
- `--checkpoint-action` — Implement actions at record checkpoints.
- `--quoting-style` — Implement choosing the listing quoting convention.
- `--quote-chars` — Implement forcing escapes for selected bytes.
- `--no-quote-chars` — Implement removing selected forced escapes.
- `--show-defaults` — Implement reporting built-in archive settings.
- `--warning` — Implement selecting diagnostic classes.

## Tested refusals outside the numerator

Each case has the same ID as its option without the leading dashes.

- `--acls` — Refuse because the filesystem lacks ACL support.
- `--selinux` — Refuse because the system lacks SELinux contexts.
- `--rmt-command` — Refuse because remote tape transport is unavailable.
- `--rsh-command` — Refuse because remote tape transport is unavailable.
