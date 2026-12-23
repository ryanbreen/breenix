The script that GNU shar writes is the text of a GPL program, so Wonderland's
archives are its own design and are not compared with it. Every case that
writes an archive writes it to a file and does not record that file. What is
compared is which files are saved, how each is stored, the output files that a
size limit starts, the messages, and the exit statuses.

The archives are checked in two other ways:

- unshar's suite has archives that this shar made, and its goldens record what
  the reference's `unshar` unpacked from them.
- The host tests in `tests/cli.rs` run archives with `/bin/sh` and compare the
  files, with awkward names, lines that the script must protect, binary files,
  each compressor, and split archives.

Observed, and followed:

- A file that does not exist is reported, and the status is 0. The manual lists
  2 for it.
- A uuencoded file is announced as `(text)`.
- A file named after `-z`, `-j`, or `-C` is compressed whatever `-B`, `-T`, or
  `-M` says.

Different on purpose, and covered by host tests:

- Usage errors are in the form `shar: message`. The reference prints its usage,
  and its messages name the installed program's path.
- `-L` keeps each output file within the limit, header and all. The reference's
  first file is over it, so the number of files can differ. The `split-limit`
  case has a size where they agree.
- `-T` uuencodes a file that a here-document cannot hold (one with a NUL or without
  a last newline), or with a line too long for `-L`, and says so. The reference
  stores it as text.
- `-V` always stores text, because its script may not need uudecode, and refuses a
  file that a here-document cannot hold. The reference takes `-B` with `-V`.
- No output file is written before every file is in the archive, so a file that
  cannot be stored leaves no part of an archive.
- The script keeps its own files in a directory that it makes, and fails when
  something has the directory's name.
- `-p` reads every option between files before it saves the first file.
- The script does not record the date, the source directory, or, without `-a`,
  the user and the host.
- `-Z` and `-b` (compress), `-R`, `-r`, and `.sharrc` files are not provided. The
  pinned reference refuses `-Z` and `-b` as well.
